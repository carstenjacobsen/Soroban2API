//! Minimal Stellar RPC client: ledger lookups, simulation, and (with a signing
//! key) submitting transactions.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stellar_xdr::curr::{
    AccountId, DecoratedSignature, Hash, HostFunction, InvokeContractArgs, InvokeHostFunctionOp,
    LedgerEntryData, LedgerKey, LedgerKeyAccount, Limits, Memo, MuxedAccount, Operation,
    OperationBody, Preconditions, PublicKey, ReadXdr, ScAddress, ScSymbol, ScVal, SequenceNumber,
    Signature, SignatureHint, SorobanAuthorizationEntry, SorobanCredentials, SorobanTransactionData, Transaction,
    TransactionEnvelope, TransactionExt, TransactionMeta, TransactionResult,
    TransactionSignaturePayload, TransactionSignaturePayloadTaggedTransaction,
    TransactionV1Envelope, Uint256, WriteXdr,
};
use tokio::sync::Mutex;

/// Why a contract call didn't produce a value.
#[derive(Debug)]
pub enum CallError {
    /// The contract, host or ledger rejected the call (bad input, panic, failed tx...).
    Contract(String),
    /// A write was requested but no signing key is configured.
    NotConfigured,
    /// The call needs authorization from accounts other than the signer.
    Unauthorized(String),
    /// The RPC couldn't be reached or answered nonsense.
    Upstream(anyhow::Error),
}

impl From<anyhow::Error> for CallError {
    fn from(e: anyhow::Error) -> Self {
        CallError::Upstream(e)
    }
}

impl From<stellar_xdr::curr::Error> for CallError {
    fn from(e: stellar_xdr::curr::Error) -> Self {
        CallError::Upstream(e.into())
    }
}

/// The result of a call. `tx_hash` is set when it was submitted on-chain.
#[derive(Debug)]
pub struct Outcome {
    pub value: ScVal,
    pub tx_hash: Option<String>,
}

/// The account that signs and pays for submitted transactions.
pub struct Signer {
    key: SigningKey,
    network_id: [u8; 32],
    /// One submission at a time, so sequence numbers don't collide.
    lock: Mutex<()>,
}

impl Signer {
    pub fn public_key(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    pub fn address(&self) -> String {
        stellar_strkey::ed25519::PublicKey(self.public_key()).to_string()
    }

    fn sign(&self, tx: &Transaction) -> Result<DecoratedSignature> {
        let payload = TransactionSignaturePayload {
            network_id: Hash(self.network_id),
            tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(tx.clone()),
        };
        let hash: [u8; 32] = Sha256::digest(payload.to_xdr(Limits::none())?).into();
        let pk = self.public_key();
        Ok(DecoratedSignature {
            hint: SignatureHint(pk[28..].try_into()?),
            signature: Signature(self.key.sign(&hash).to_bytes().to_vec().try_into()?),
        })
    }
}

/// What `simulateTransaction` said.
struct Simulation {
    result: Result<ScVal, String>,
    auth: Vec<SorobanAuthorizationEntry>,
    data: Option<SorobanTransactionData>,
    min_resource_fee: u32,
}

const BASE_FEE: u32 = 100;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const POLL_ATTEMPTS: u32 = 30;

pub struct Rpc {
    url: String,
    http: reqwest::Client,
    signer: Option<Signer>,
}

impl Rpc {
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into(), http: reqwest::Client::new(), signer: None }
    }

    /// Enables submitting writes, signed by `secret` (an `S...` key). The
    /// network passphrase is read from the RPC so it can't be mismatched.
    pub async fn with_signer(mut self, secret: &str) -> Result<Self> {
        let seed = match stellar_strkey::Strkey::from_string(secret.trim()) {
            Ok(stellar_strkey::Strkey::PrivateKeyEd25519(k)) => k.0,
            _ => bail!("the source secret must be an S... secret key"),
        };
        let network = self.call("getNetwork", json!({})).await?;
        let passphrase = network["passphrase"].as_str().ok_or_else(|| anyhow!("getNetwork: no passphrase"))?;
        self.signer = Some(Signer {
            key: SigningKey::from_bytes(&seed),
            network_id: Sha256::digest(passphrase.as_bytes()).into(),
            lock: Mutex::new(()),
        });
        Ok(self)
    }

    pub fn signer(&self) -> Option<&Signer> {
        self.signer.as_ref()
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let resp: Value = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("RPC request to {} failed", self.url))?
            .error_for_status()?
            .json()
            .await?;
        if let Some(err) = resp.get("error") {
            bail!("RPC {method} error: {err}");
        }
        resp.get("result").cloned().ok_or_else(|| anyhow!("RPC {method}: no result"))
    }

    pub async fn get_ledger_entry(&self, key: &LedgerKey) -> Result<Option<LedgerEntryData>> {
        let result = self
            .call("getLedgerEntries", json!({ "keys": [key.to_xdr_base64(Limits::none())?] }))
            .await?;
        let Some(entry) = result["entries"].as_array().and_then(|e| e.first()) else {
            return Ok(None);
        };
        let xdr = entry["xdr"].as_str().ok_or_else(|| anyhow!("ledger entry without xdr"))?;
        Ok(Some(LedgerEntryData::from_xdr_base64(xdr, Limits::none())?))
    }

    /// Calls `contract.function(args)`: simulated for reads, signed and
    /// submitted for writes.
    pub async fn invoke(
        &self,
        contract: ScAddress,
        function: &str,
        args: Vec<ScVal>,
        write: bool,
    ) -> Result<Outcome, CallError> {
        let op = invoke_op(contract, function, args)?;
        if !write {
            // Read-only simulation needs no real account: use the all-zero
            // key, like the JS SDK does for view calls.
            let tx = transaction([0; 32], 1, BASE_FEE, op)?;
            let value = self.simulate(&tx).await?.result.map_err(CallError::Contract)?;
            return Ok(Outcome { value, tx_hash: None });
        }
        let signer = self.signer.as_ref().ok_or(CallError::NotConfigured)?;
        self.submit(signer, op).await
    }

    async fn simulate(&self, tx: &Transaction) -> Result<Simulation> {
        let envelope = TransactionEnvelope::Tx(TransactionV1Envelope { tx: tx.clone(), signatures: Default::default() });
        let r = self
            .call("simulateTransaction", json!({ "transaction": envelope.to_xdr_base64(Limits::none())? }))
            .await?;
        if let Some(err) = r.get("error").and_then(Value::as_str) {
            return Ok(Simulation { result: Err(err.to_string()), auth: vec![], data: None, min_resource_fee: 0 });
        }
        if r.get("restorePreamble").is_some() {
            return Ok(Simulation {
                result: Err("some ledger entries this call needs are archived and must be restored first".into()),
                auth: vec![],
                data: None,
                min_resource_fee: 0,
            });
        }
        let first = &r["results"][0];
        let value = first["xdr"].as_str().ok_or_else(|| anyhow!("simulation returned no result: {r}"))?;
        let auth = first["auth"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|a| SorobanAuthorizationEntry::from_xdr_base64(a, Limits::none()))
            .collect::<Result<Vec<_>, _>>()?;
        let data = r["transactionData"]
            .as_str()
            .map(|d| SorobanTransactionData::from_xdr_base64(d, Limits::none()))
            .transpose()?;
        let min_resource_fee = match &r["minResourceFee"] {
            Value::String(s) => s.parse()?,
            Value::Number(n) => n.as_u64().ok_or_else(|| anyhow!("bad minResourceFee"))?.try_into()?,
            _ => 0,
        };
        Ok(Simulation { result: Ok(ScVal::from_xdr_base64(value, Limits::none())?), auth, data, min_resource_fee })
    }

    async fn submit(&self, signer: &Signer, mut op: Operation) -> Result<Outcome, CallError> {
        let _guard = signer.lock.lock().await;
        let source = signer.public_key();

        // 1. Next sequence number for the source account.
        let account_key = LedgerKey::Account(LedgerKeyAccount {
            account_id: AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(source))),
        });
        let seq = match self.get_ledger_entry(&account_key).await? {
            Some(LedgerEntryData::Account(a)) => a.seq_num.0 + 1,
            _ => return Err(CallError::Contract(format!("source account {} does not exist on this network", signer.address()))),
        };

        // 2. Simulate to learn the footprint, auth entries and resource fee.
        let sim = self.simulate(&transaction(source, seq, BASE_FEE, op.clone())?).await?;
        let simulated_value = sim.result.map_err(CallError::Contract)?;
        let data = sim.data.ok_or_else(|| anyhow!("simulation returned no transactionData"))?;

        // 3. Check that we can provide every authorization the call needs.
        //    Otherwise it would fail on-chain, after paying the fee.
        let auth = authorize_as_source(sim.auth, source).map_err(|others| {
            CallError::Unauthorized(format!(
                "this call needs authorization from {}, but Soroban2API signs as {}. \
                 Use {} for the address argument that the contract calls require_auth() on.",
                others.join(", "),
                signer.address(),
                signer.address(),
            ))
        })?;

        // 4. Assemble, sign, send.
        if let OperationBody::InvokeHostFunction(ref mut ihf) = op.body {
            ihf.auth = auth.try_into()?;
        }
        let fee = BASE_FEE.checked_add(sim.min_resource_fee).ok_or_else(|| anyhow!("fee overflow"))?;
        let mut tx = transaction(source, seq, fee, op)?;
        tx.ext = TransactionExt::V1(data);
        let signature = signer.sign(&tx)?;
        let envelope = TransactionEnvelope::Tx(TransactionV1Envelope { tx, signatures: vec![signature].try_into()? });

        let sent = self
            .call("sendTransaction", json!({ "transaction": envelope.to_xdr_base64(Limits::none())? }))
            .await?;
        let hash = sent["hash"].as_str().ok_or_else(|| anyhow!("sendTransaction: no hash"))?.to_string();
        match sent["status"].as_str() {
            Some("PENDING") | Some("DUPLICATE") => {}
            Some("ERROR") => {
                let reason = sent["errorResultXdr"]
                    .as_str()
                    .and_then(|x| TransactionResult::from_xdr_base64(x, Limits::none()).ok())
                    .map(|r| format!("{:?}", r.result))
                    .unwrap_or_else(|| sent.to_string());
                return Err(CallError::Contract(format!("transaction {hash} rejected: {reason}")));
            }
            other => return Err(CallError::Upstream(anyhow!("sendTransaction status {other:?}: {sent}"))),
        }

        // 5. Wait for it to land.
        for _ in 0..POLL_ATTEMPTS {
            tokio::time::sleep(POLL_INTERVAL).await;
            let r = self.call("getTransaction", json!({ "hash": hash })).await?;
            match r["status"].as_str() {
                Some("NOT_FOUND") => continue,
                Some("SUCCESS") => {
                    // Prefer the on-chain return value; fall back to the simulated one.
                    let value = r["resultMetaXdr"]
                        .as_str()
                        .and_then(|m| TransactionMeta::from_xdr_base64(m, Limits::none()).ok())
                        .and_then(return_value)
                        .unwrap_or(simulated_value);
                    return Ok(Outcome { value, tx_hash: Some(hash) });
                }
                Some("FAILED") => {
                    let reason = r["resultXdr"]
                        .as_str()
                        .and_then(|x| TransactionResult::from_xdr_base64(x, Limits::none()).ok())
                        .map(|r| format!("{:?}", r.result))
                        .unwrap_or_default();
                    return Err(CallError::Contract(format!("transaction {hash} failed: {reason}")));
                }
                other => return Err(CallError::Upstream(anyhow!("getTransaction status {other:?}"))),
            }
        }
        Err(CallError::Upstream(anyhow!("transaction {hash} not confirmed after {POLL_ATTEMPTS}s")))
    }
}

/// Keeps the auth entries the source account covers by signing the
/// transaction (rewriting its own address credentials to source-account
/// credentials). Returns the other addresses if any entry needs someone else.
fn authorize_as_source(
    entries: Vec<SorobanAuthorizationEntry>,
    source: [u8; 32],
) -> Result<Vec<SorobanAuthorizationEntry>, Vec<String>> {
    let source_address = ScAddress::Account(AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(source))));
    let mut others = Vec::new();
    let entries = entries
        .into_iter()
        .map(|mut e| {
            if let SorobanCredentials::Address(c) = &e.credentials {
                if c.address == source_address {
                    e.credentials = SorobanCredentials::SourceAccount;
                } else {
                    let a = crate::convert::address_string(&c.address);
                    if !others.contains(&a) {
                        others.push(a);
                    }
                }
            }
            e
        })
        .collect();
    if others.is_empty() { Ok(entries) } else { Err(others) }
}

fn return_value(meta: TransactionMeta) -> Option<ScVal> {
    match meta {
        TransactionMeta::V3(m) => m.soroban_meta.map(|s| s.return_value),
        TransactionMeta::V4(m) => m.soroban_meta.and_then(|s| s.return_value),
        _ => None,
    }
}

fn invoke_op(contract: ScAddress, function: &str, args: Vec<ScVal>) -> Result<Operation> {
    Ok(Operation {
        source_account: None,
        body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: HostFunction::InvokeContract(InvokeContractArgs {
                contract_address: contract,
                function_name: ScSymbol(function.try_into()?),
                args: args.try_into()?,
            }),
            auth: Default::default(),
        }),
    })
}

fn transaction(source: [u8; 32], seq: i64, fee: u32, op: Operation) -> Result<Transaction> {
    Ok(Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(source)),
        fee,
        seq_num: SequenceNumber(seq),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: vec![op].try_into()?,
        ext: TransactionExt::V0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const XLM: &str = "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC";

    /// Hits public testnet: `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn simulate_on_testnet() {
        let rpc = Rpc::new("https://soroban-testnet.stellar.org");
        // Native XLM Stellar Asset Contract on testnet.
        let xlm = crate::contract::parse_contract_id(XLM).unwrap();
        let out = rpc.invoke(crate::contract::contract_address(xlm), "decimals", vec![], false).await.unwrap();
        assert_eq!(out.value, ScVal::U32(7));
        // Writes without a signer are refused.
        let err = rpc.invoke(crate::contract::contract_address(xlm), "decimals", vec![], true).await.unwrap_err();
        assert!(matches!(err, CallError::NotConfigured));
        // And loading a SAC by address is refused with a clear message.
        let err = crate::contract::load_from_network(&rpc, XLM).await.unwrap_err();
        assert!(err.to_string().contains("Stellar Asset Contract"), "{err}");
    }

    fn auth_entry(credentials: SorobanCredentials) -> SorobanAuthorizationEntry {
        use stellar_xdr::curr::{SorobanAuthorizedFunction, SorobanAuthorizedInvocation};
        SorobanAuthorizationEntry {
            credentials,
            root_invocation: SorobanAuthorizedInvocation {
                function: SorobanAuthorizedFunction::ContractFn(InvokeContractArgs {
                    contract_address: crate::contract::contract_address([2; 32]),
                    function_name: ScSymbol("create_poll".try_into().unwrap()),
                    args: Default::default(),
                }),
                sub_invocations: Default::default(),
            },
        }
    }

    fn address_creds(account: [u8; 32]) -> SorobanCredentials {
        SorobanCredentials::Address(stellar_xdr::curr::SorobanAddressCredentials {
            address: ScAddress::Account(AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(account)))),
            nonce: 1,
            signature_expiration_ledger: 0,
            signature: ScVal::Void,
        })
    }

    #[test]
    fn auth_from_source_is_covered() {
        let me = [1; 32];
        let out = authorize_as_source(
            vec![auth_entry(SorobanCredentials::SourceAccount), auth_entry(address_creds(me))],
            me,
        )
        .unwrap();
        assert!(out.iter().all(|e| e.credentials == SorobanCredentials::SourceAccount));
    }

    #[test]
    fn auth_from_others_is_refused() {
        let other = [9; 32];
        let err = authorize_as_source(vec![auth_entry(address_creds(other)), auth_entry(address_creds(other))], [1; 32])
            .unwrap_err();
        assert_eq!(err, vec![stellar_strkey::ed25519::PublicKey(other).to_string()]);
    }

    #[test]
    fn signature_hint_is_last_four_key_bytes() {
        let signer = Signer { key: SigningKey::from_bytes(&[1; 32]), network_id: [0; 32], lock: Mutex::new(()) };
        let tx = transaction(signer.public_key(), 1, BASE_FEE, invoke_op(crate::contract::contract_address([2; 32]), "f", vec![]).unwrap()).unwrap();
        let sig = signer.sign(&tx).unwrap();
        assert_eq!(sig.hint.0, signer.public_key()[28..]);
        assert_eq!(sig.signature.0.len(), 64);
    }
}
