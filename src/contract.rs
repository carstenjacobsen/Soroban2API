//! Loading a contract's WASM (from the network or a file) and reading the two
//! custom sections Soroban2API cares about:
//!
//! * `contractmetav0` – the `contractmeta!()` key/value pairs (our route table)
//! * `contractspecv0` – the function and type signatures (how to encode args)

use std::{collections::HashMap, io::Cursor};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use stellar_xdr::curr::{
    ContractDataDurability, ContractExecutable, ContractId, Hash, LedgerEntryData, LedgerKey,
    LedgerKeyContractCode, LedgerKeyContractData, Limited, Limits, ReadXdr, ScAddress,
    ScMetaEntry, ScSpecEntry, ScSpecFunctionV0, ScVal,
};

use crate::rpc::Rpc;

/// What the service was pointed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A deployed contract: every route calls this contract.
    Contract([u8; 32]),
    /// Only a WASM hash: routes are served per contract under `/{contract}/...`.
    Wasm,
}

/// A contract's WASM plus what was parsed out of it.
#[derive(Debug, Clone)]
pub struct ContractInfo {
    pub wasm_hash: [u8; 32],
    pub meta: Vec<(String, String)>,
    pub spec: Spec,
}

impl ContractInfo {
    pub fn from_wasm(wasm: &[u8]) -> Result<Self> {
        let mut meta = Vec::new();
        let mut spec_entries = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(wasm) {
            if let wasmparser::Payload::CustomSection(section) = payload.context("invalid wasm")? {
                match section.name() {
                    "contractmetav0" => {
                        for entry in read_all::<ScMetaEntry>(section.data())? {
                            let ScMetaEntry::ScMetaV0(m) = entry;
                            meta.push((
                                m.key.to_utf8_string_lossy(),
                                m.val.to_utf8_string_lossy(),
                            ));
                        }
                    }
                    "contractspecv0" => spec_entries.extend(read_all::<ScSpecEntry>(section.data())?),
                    _ => {}
                }
            }
        }
        Ok(Self {
            wasm_hash: Sha256::digest(wasm).into(),
            meta,
            spec: Spec::new(spec_entries),
        })
    }
}

fn read_all<T: ReadXdr>(data: &[u8]) -> Result<Vec<T>> {
    let mut reader = Limited::new(Cursor::new(data), Limits::none());
    T::read_xdr_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .context("malformed XDR in contract custom section")
}

/// The contract's interface, indexed by name.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    pub functions: HashMap<String, ScSpecFunctionV0>,
    /// User-defined types (structs, unions, enums) by name.
    pub types: HashMap<String, ScSpecEntry>,
    /// `#[contracterror]` cases by code: (name, doc comment).
    pub errors: HashMap<u32, (String, String)>,
}

impl Spec {
    pub fn new(entries: Vec<ScSpecEntry>) -> Self {
        let mut spec = Spec::default();
        for entry in entries {
            match &entry {
                ScSpecEntry::FunctionV0(f) => {
                    spec.functions.insert(f.name.to_utf8_string_lossy(), f.clone());
                }
                ScSpecEntry::UdtStructV0(s) => {
                    spec.types.insert(s.name.to_utf8_string_lossy(), entry.clone());
                }
                ScSpecEntry::UdtUnionV0(u) => {
                    spec.types.insert(u.name.to_utf8_string_lossy(), entry.clone());
                }
                ScSpecEntry::UdtEnumV0(e) => {
                    spec.types.insert(e.name.to_utf8_string_lossy(), entry.clone());
                }
                ScSpecEntry::UdtErrorEnumV0(e) => {
                    for c in e.cases.iter() {
                        spec.errors
                            .entry(c.value)
                            .or_insert_with(|| (c.name.to_utf8_string_lossy(), c.doc.to_utf8_string_lossy()));
                    }
                }
                _ => {}
            }
        }
        spec
    }
}

/// Parses `C...` contract strkeys.
pub fn parse_contract_id(s: &str) -> Result<[u8; 32]> {
    match stellar_strkey::Strkey::from_string(s) {
        Ok(stellar_strkey::Strkey::Contract(c)) => Ok(c.0),
        _ => bail!("`{s}` is not a contract address (C...)"),
    }
}

pub fn contract_address(id: [u8; 32]) -> ScAddress {
    ScAddress::Contract(ContractId(Hash(id)))
}

/// Resolves a contract address (`C...`), a 64-char hex WASM hash, or a 64-char
/// hex contract ID into its WASM and a [`Target`].
pub async fn load_from_network(rpc: &Rpc, input: &str) -> Result<(Target, Vec<u8>)> {
    let input = input.trim();
    if input.starts_with('C') {
        let id = parse_contract_id(input)?;
        let wasm = fetch_contract_wasm(rpc, id).await?;
        return Ok((Target::Contract(id), wasm));
    }
    let bytes: [u8; 32] = hex::decode(input)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("expected a contract address (C...) or a 32-byte hex hash, got `{input}`"))?;
    if let Some(wasm) = fetch_wasm(rpc, bytes).await? {
        return Ok((Target::Wasm, wasm));
    }
    // Not a WASM hash on this network; maybe it's a raw contract ID.
    let wasm = fetch_contract_wasm(rpc, bytes)
        .await
        .with_context(|| format!("`{input}` is neither an installed WASM hash nor a contract ID"))?;
    Ok((Target::Contract(bytes), wasm))
}

async fn fetch_contract_wasm(rpc: &Rpc, id: [u8; 32]) -> Result<Vec<u8>> {
    let key = LedgerKey::ContractData(LedgerKeyContractData {
        contract: contract_address(id),
        key: ScVal::LedgerKeyContractInstance,
        durability: ContractDataDurability::Persistent,
    });
    let entry = rpc
        .get_ledger_entry(&key)
        .await?
        .ok_or_else(|| anyhow!("contract {} not found", stellar_strkey::Contract(id)))?;
    let LedgerEntryData::ContractData(data) = entry else {
        bail!("unexpected ledger entry for contract instance");
    };
    let ScVal::ContractInstance(instance) = data.val else {
        bail!("unexpected contract instance value");
    };
    match instance.executable {
        ContractExecutable::Wasm(Hash(hash)) => fetch_wasm(rpc, hash)
            .await?
            .ok_or_else(|| anyhow!("WASM {} for the contract is not on the ledger", hex::encode(hash))),
        ContractExecutable::StellarAsset => {
            bail!("this is a Stellar Asset Contract; it has no contractmeta routes")
        }
    }
}

async fn fetch_wasm(rpc: &Rpc, hash: [u8; 32]) -> Result<Option<Vec<u8>>> {
    let key = LedgerKey::ContractCode(LedgerKeyContractCode { hash: Hash(hash) });
    match rpc.get_ledger_entry(&key).await? {
        Some(LedgerEntryData::ContractCode(code)) => Ok(Some(code.code.to_vec())),
        Some(_) => bail!("unexpected ledger entry for contract code"),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const HELLO_WASM: &[u8] =
        include_bytes!("../contracts/hello/target/wasm32v1-none/release/hello.wasm");

    #[test]
    fn reads_meta_and_spec() {
        let info = ContractInfo::from_wasm(HELLO_WASM).unwrap();
        assert!(info.meta.contains(&("hello/:to".into(), "GET".into())));
        let f = &info.spec.functions["hello"];
        assert_eq!(f.inputs.len(), 1);
        assert_eq!(f.inputs[0].name.to_utf8_string_lossy(), "to");
    }
}
