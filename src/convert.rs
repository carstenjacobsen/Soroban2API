//! JSON <-> `ScVal`.
//!
//! Inputs are converted using the contract spec, so `"claude"` becomes a
//! `Symbol` for a `Symbol` argument and a `String` for a `String` argument.
//! Path and query values arrive as strings; for compound types those strings
//! are parsed as JSON (`?ids=[1,2,3]`).
//!
//! Outputs use the function's return type when there is one ([`to_json_typed`]):
//! structs become objects, enum cases their names, union variants `"Name"` or
//! `{"Name": value}` (the same shapes inputs accept). Underneath, symbols and
//! strings become JSON strings, 64-bit integers numbers, 128-bit integers
//! numbers when they fit in 64 bits and decimal strings otherwise, bytes hex,
//! addresses strkeys.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{Map, Number, Value};
use stellar_xdr::curr::{
    AccountId, Duration, Int128Parts, Int256Parts, PublicKey, ScAddress, ScBytes, ScMap,
    ScMapEntry, ScSpecEntry, ScSpecTypeDef, ScString, ScSymbol, ScVal, ScVec, TimePoint,
    UInt128Parts, UInt256Parts, Uint256,
};

use crate::contract::Spec;

// ---------------------------------------------------------------- JSON -> ScVal

pub fn to_scval(v: &Value, ty: &ScSpecTypeDef, spec: &Spec) -> Result<ScVal> {
    use ScSpecTypeDef as T;

    // Path/query params are strings; let them carry JSON for compound types.
    if let Value::String(s) = v {
        if matches!(ty, T::Vec(_) | T::Map(_) | T::Tuple(_)) || is_struct_like(ty, spec) {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                return to_scval(&parsed, ty, spec);
            }
        }
    }

    Ok(match ty {
        T::Void => ScVal::Void,
        T::Bool => ScVal::Bool(match v {
            Value::Bool(b) => *b,
            Value::String(s) => s.parse().with_context(|| format!("`{s}` is not a bool"))?,
            _ => bail!("expected a bool, got {v}"),
        }),
        T::U32 => ScVal::U32(num(v)?),
        T::I32 => ScVal::I32(num(v)?),
        T::U64 => ScVal::U64(num(v)?),
        T::I64 => ScVal::I64(num(v)?),
        T::Timepoint => ScVal::Timepoint(TimePoint(num(v)?)),
        T::Duration => ScVal::Duration(Duration(num(v)?)),
        T::U128 => {
            let n: u128 = num(v)?;
            ScVal::U128(UInt128Parts { hi: (n >> 64) as u64, lo: n as u64 })
        }
        T::I128 => {
            let n: i128 = num(v)?;
            ScVal::I128(Int128Parts { hi: (n >> 64) as i64, lo: n as u64 })
        }
        T::U256 | T::I256 => bail!("256-bit integer arguments are not supported yet"),
        T::Symbol => symbol(str(v)?)?,
        T::String => ScVal::String(ScString(str(v)?.try_into()?)),
        T::Bytes => ScVal::Bytes(ScBytes(hex_bytes(v)?.try_into()?)),
        T::BytesN(n) => {
            let b = hex_bytes(v)?;
            if b.len() != n.n as usize {
                bail!("expected {} bytes, got {}", n.n, b.len());
            }
            ScVal::Bytes(ScBytes(b.try_into()?))
        }
        T::Address | T::MuxedAddress => ScVal::Address(parse_address(str(v)?)?),
        T::Option(o) => match v {
            Value::Null => ScVal::Void,
            _ => to_scval(v, &o.value_type, spec)?,
        },
        T::Vec(t) => {
            let items = array(v)?
                .iter()
                .map(|i| to_scval(i, &t.element_type, spec))
                .collect::<Result<Vec<_>>>()?;
            ScVal::Vec(Some(ScVec(items.try_into()?)))
        }
        T::Tuple(t) => {
            let items = array(v)?;
            if items.len() != t.value_types.len() {
                bail!("expected a {}-tuple", t.value_types.len());
            }
            let vals = items
                .iter()
                .zip(t.value_types.iter())
                .map(|(i, ty)| to_scval(i, ty, spec))
                .collect::<Result<Vec<_>>>()?;
            ScVal::Vec(Some(ScVec(vals.try_into()?)))
        }
        T::Map(m) => {
            let pairs: Vec<(ScVal, ScVal)> = match v {
                Value::Object(o) => o
                    .iter()
                    .map(|(k, val)| {
                        Ok((to_scval(&Value::String(k.clone()), &m.key_type, spec)?, to_scval(val, &m.value_type, spec)?))
                    })
                    .collect::<Result<_>>()?,
                Value::Array(a) => a
                    .iter()
                    .map(|pair| match pair.as_array().map(Vec::as_slice) {
                        Some([k, val]) => Ok((to_scval(k, &m.key_type, spec)?, to_scval(val, &m.value_type, spec)?)),
                        _ => bail!("map entries must be [key, value] pairs"),
                    })
                    .collect::<Result<_>>()?,
                _ => bail!("expected an object or a list of [key, value] pairs"),
            };
            sorted_map(pairs)?
        }
        T::Udt(u) => udt_to_scval(v, &u.name.to_utf8_string_lossy(), spec)?,
        T::Val => infer(v)?,
        T::Result(_) | T::Error => bail!("unsupported argument type {ty:?}"),
    })
}

fn is_struct_like(ty: &ScSpecTypeDef, spec: &Spec) -> bool {
    match ty {
        ScSpecTypeDef::Udt(u) => matches!(
            spec.types.get(&u.name.to_utf8_string_lossy()),
            Some(ScSpecEntry::UdtStructV0(_) | ScSpecEntry::UdtUnionV0(_))
        ),
        _ => false,
    }
}

fn udt_to_scval(v: &Value, name: &str, spec: &Spec) -> Result<ScVal> {
    let entry = spec.types.get(name).ok_or_else(|| anyhow!("unknown type `{name}`"))?;
    match entry {
        ScSpecEntry::UdtStructV0(s) => {
            let tuple_struct = s.fields.first().is_some_and(|f| f.name.to_utf8_string_lossy() == "0");
            if tuple_struct {
                let items = array(v)?;
                let vals = s
                    .fields
                    .iter()
                    .zip(items)
                    .map(|(f, i)| to_scval(i, &f.type_, spec))
                    .collect::<Result<Vec<_>>>()?;
                return Ok(ScVal::Vec(Some(ScVec(vals.try_into()?))));
            }
            let obj = v.as_object().ok_or_else(|| anyhow!("expected an object for `{name}`"))?;
            let pairs = s
                .fields
                .iter()
                .map(|f| {
                    let field = f.name.to_utf8_string_lossy();
                    let val = obj.get(&field).ok_or_else(|| anyhow!("`{name}` is missing field `{field}`"))?;
                    Ok((symbol(&field)?, to_scval(val, &f.type_, spec).with_context(|| format!("field `{field}`"))?))
                })
                .collect::<Result<Vec<_>>>()?;
            sorted_map(pairs)
        }
        ScSpecEntry::UdtUnionV0(u) => {
            use stellar_xdr::curr::ScSpecUdtUnionCaseV0 as Case;
            // Accept "Variant", ["Variant", ...args] or {"Variant": [...args]}.
            let (tag, args): (&str, Vec<Value>) = match v {
                Value::String(s) => (s, vec![]),
                Value::Array(a) => (
                    a.first().and_then(Value::as_str).ok_or_else(|| anyhow!("expected [\"Variant\", ...]"))?,
                    a[1..].to_vec(),
                ),
                Value::Object(o) if o.len() == 1 => {
                    let (k, val) = o.iter().next().unwrap();
                    (k.as_str(), val.as_array().cloned().unwrap_or_else(|| vec![val.clone()]))
                }
                _ => bail!("expected a variant of `{name}`"),
            };
            for case in u.cases.iter() {
                match case {
                    Case::VoidV0(c) if c.name.to_utf8_string_lossy() == tag => {
                        return Ok(ScVal::Vec(Some(ScVec(vec![symbol(tag)?].try_into()?))));
                    }
                    Case::TupleV0(c) if c.name.to_utf8_string_lossy() == tag => {
                        if args.len() != c.type_.len() {
                            bail!("`{name}::{tag}` takes {} values", c.type_.len());
                        }
                        let mut vals = vec![symbol(tag)?];
                        for (a, t) in args.iter().zip(c.type_.iter()) {
                            vals.push(to_scval(a, t, spec)?);
                        }
                        return Ok(ScVal::Vec(Some(ScVec(vals.try_into()?))));
                    }
                    _ => {}
                }
            }
            bail!("`{tag}` is not a variant of `{name}`")
        }
        ScSpecEntry::UdtEnumV0(e) => {
            if let Some(s) = v.as_str() {
                if let Some(c) = e.cases.iter().find(|c| c.name.to_utf8_string_lossy() == s) {
                    return Ok(ScVal::U32(c.value));
                }
            }
            Ok(ScVal::U32(num(v)?))
        }
        _ => bail!("unsupported type `{name}`"),
    }
}

/// Soroban maps must be sorted by key.
fn sorted_map(mut pairs: Vec<(ScVal, ScVal)>) -> Result<ScVal> {
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let entries: Vec<ScMapEntry> = pairs.into_iter().map(|(key, val)| ScMapEntry { key, val }).collect();
    Ok(ScVal::Map(Some(ScMap(entries.try_into()?))))
}

/// Best effort for untyped (`Val`) arguments.
fn infer(v: &Value) -> Result<ScVal> {
    Ok(match v {
        Value::Null => ScVal::Void,
        Value::Bool(b) => ScVal::Bool(*b),
        Value::Number(n) if n.is_u64() => ScVal::U64(n.as_u64().unwrap()),
        Value::Number(n) if n.is_i64() => ScVal::I64(n.as_i64().unwrap()),
        Value::String(s) => ScVal::String(ScString(s.as_str().try_into()?)),
        Value::Array(a) => {
            let vals = a.iter().map(infer).collect::<Result<Vec<_>>>()?;
            ScVal::Vec(Some(ScVec(vals.try_into()?)))
        }
        Value::Object(o) => sorted_map(o.iter().map(|(k, v)| Ok((symbol(k)?, infer(v)?))).collect::<Result<_>>()?)?,
        _ => bail!("cannot infer a type for {v}"),
    })
}

fn symbol(s: &str) -> Result<ScVal> {
    if s.len() > 32 || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("invalid symbol `{s}` (max 32 chars of a-z, A-Z, 0-9, _)");
    }
    Ok(ScVal::Symbol(ScSymbol(s.try_into()?)))
}

fn num<N: std::str::FromStr>(v: &Value) -> Result<N> {
    let s = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => bail!("expected a number, got {v}"),
    };
    s.trim().parse().map_err(|_| anyhow!("`{s}` is not a valid number for this argument"))
}

fn str(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| anyhow!("expected a string, got {v}"))
}

fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().ok_or_else(|| anyhow!("expected an array, got {v}"))
}

fn hex_bytes(v: &Value) -> Result<Vec<u8>> {
    let s = str(v)?;
    hex::decode(s.strip_prefix("0x").unwrap_or(s)).with_context(|| format!("`{s}` is not hex"))
}

fn parse_address(s: &str) -> Result<ScAddress> {
    use stellar_strkey::Strkey;
    match Strkey::from_string(s) {
        Ok(Strkey::PublicKeyEd25519(pk)) => {
            Ok(ScAddress::Account(AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(pk.0)))))
        }
        Ok(Strkey::Contract(c)) => Ok(crate::contract::contract_address(c.0)),
        _ => bail!("`{s}` is not a G... or C... address"),
    }
}

// ---------------------------------------------------------------- ScVal -> JSON

/// Converts a return value using its spec type, falling back to [`to_json`]
/// wherever the value doesn't have the expected shape.
pub fn to_json_typed(v: &ScVal, ty: &ScSpecTypeDef, spec: &Spec) -> Value {
    use ScSpecTypeDef as T;
    let items = |v: &ScVal| match v {
        ScVal::Vec(Some(vec)) => Some(vec.0.to_vec()),
        _ => None,
    };
    match (ty, v) {
        (T::Option(_), ScVal::Void) => Value::Null,
        (T::Option(o), _) => to_json_typed(v, &o.value_type, spec),
        (T::Result(r), _) => to_json_typed(v, &r.ok_type, spec),
        (T::Vec(t), ScVal::Vec(Some(vec))) => {
            Value::Array(vec.iter().map(|i| to_json_typed(i, &t.element_type, spec)).collect())
        }
        (T::Tuple(t), ScVal::Vec(Some(vec))) if vec.len() == t.value_types.len() => {
            Value::Array(vec.iter().zip(t.value_types.iter()).map(|(i, t)| to_json_typed(i, t, spec)).collect())
        }
        (T::Map(m), ScVal::Map(Some(map))) => {
            if matches!(*m.key_type, T::Symbol | T::String) {
                let mut obj = Map::new();
                for e in map.iter() {
                    if let Value::String(k) = to_json(&e.key) {
                        obj.insert(k, to_json_typed(&e.val, &m.value_type, spec));
                    }
                }
                Value::Object(obj)
            } else {
                Value::Array(
                    map.iter()
                        .map(|e| Value::Array(vec![to_json_typed(&e.key, &m.key_type, spec), to_json_typed(&e.val, &m.value_type, spec)]))
                        .collect(),
                )
            }
        }
        (T::Udt(u), _) => match spec.types.get(&u.name.to_utf8_string_lossy()) {
            Some(ScSpecEntry::UdtStructV0(s)) => match v {
                ScVal::Map(Some(map)) => {
                    let mut obj = Map::new();
                    for e in map.iter() {
                        let Value::String(k) = to_json(&e.key) else { continue };
                        let field = s.fields.iter().find(|f| f.name.to_utf8_string_lossy() == k);
                        let val = match field {
                            Some(f) => to_json_typed(&e.val, &f.type_, spec),
                            None => to_json(&e.val),
                        };
                        obj.insert(k, val);
                    }
                    Value::Object(obj)
                }
                ScVal::Vec(Some(vec)) => {
                    Value::Array(vec.iter().zip(s.fields.iter()).map(|(i, f)| to_json_typed(i, &f.type_, spec)).collect())
                }
                _ => to_json(v),
            },
            Some(ScSpecEntry::UdtUnionV0(un)) => {
                use stellar_xdr::curr::ScSpecUdtUnionCaseV0 as Case;
                let Some(vals) = items(v) else { return to_json(v) };
                let Some(ScVal::Symbol(tag)) = vals.first() else { return to_json(v) };
                let tag = tag.to_utf8_string_lossy();
                let args = &vals[1..];
                let case = un.cases.iter().find(|c| match c {
                    Case::VoidV0(c) => c.name.to_utf8_string_lossy() == tag,
                    Case::TupleV0(c) => c.name.to_utf8_string_lossy() == tag,
                });
                match case {
                    Some(Case::VoidV0(_)) => Value::String(tag),
                    Some(Case::TupleV0(c)) => {
                        let mut typed: Vec<Value> =
                            args.iter().zip(c.type_.iter()).map(|(a, t)| to_json_typed(a, t, spec)).collect();
                        let inner = if typed.len() == 1 { typed.remove(0) } else { Value::Array(typed) };
                        Value::Object(Map::from_iter([(tag, inner)]))
                    }
                    None => to_json(v),
                }
            }
            Some(ScSpecEntry::UdtEnumV0(e)) => match v {
                ScVal::U32(n) => e
                    .cases
                    .iter()
                    .find(|c| c.value == *n)
                    .map(|c| Value::String(c.name.to_utf8_string_lossy()))
                    .unwrap_or_else(|| (*n).into()),
                _ => to_json(v),
            },
            _ => to_json(v),
        },
        _ => to_json(v),
    }
}

pub fn to_json(v: &ScVal) -> Value {
    match v {
        ScVal::Void | ScVal::LedgerKeyContractInstance => Value::Null,
        ScVal::Bool(b) => Value::Bool(*b),
        ScVal::U32(n) => (*n).into(),
        ScVal::I32(n) => (*n).into(),
        ScVal::U64(n) => (*n).into(),
        ScVal::I64(n) => (*n).into(),
        ScVal::Timepoint(t) => t.0.into(),
        ScVal::Duration(d) => d.0.into(),
        ScVal::U128(UInt128Parts { hi, lo }) => big(((*hi as u128) << 64) | *lo as u128),
        ScVal::I128(Int128Parts { hi, lo }) => {
            let n = ((*hi as i128) << 64) | *lo as i128;
            i64::try_from(n).map(Value::from).unwrap_or_else(|_| Value::String(n.to_string()))
        }
        ScVal::U256(UInt256Parts { hi_hi, hi_lo, lo_hi, lo_lo }) => {
            Value::String(format!("0x{hi_hi:016x}{hi_lo:016x}{lo_hi:016x}{lo_lo:016x}"))
        }
        ScVal::I256(Int256Parts { hi_hi, hi_lo, lo_hi, lo_lo }) => {
            Value::String(format!("0x{hi_hi:016x}{hi_lo:016x}{lo_hi:016x}{lo_lo:016x}"))
        }
        ScVal::Bytes(b) => Value::String(hex::encode(b.as_slice())),
        ScVal::String(s) => Value::String(s.to_utf8_string_lossy()),
        ScVal::Symbol(s) => Value::String(s.to_utf8_string_lossy()),
        ScVal::Vec(v) => Value::Array(v.iter().flat_map(|v| v.iter()).map(to_json).collect()),
        ScVal::Map(m) => {
            let entries: Vec<&ScMapEntry> = m.iter().flat_map(|m| m.iter()).collect();
            let all_string_keys = entries.iter().all(|e| matches!(e.key, ScVal::Symbol(_) | ScVal::String(_)));
            if all_string_keys {
                let mut obj = Map::new();
                for e in entries {
                    if let Value::String(k) = to_json(&e.key) {
                        obj.insert(k, to_json(&e.val));
                    }
                }
                Value::Object(obj)
            } else {
                Value::Array(entries.iter().map(|e| Value::Array(vec![to_json(&e.key), to_json(&e.val)])).collect())
            }
        }
        ScVal::Address(a) => Value::String(address_string(a)),
        ScVal::Error(e) => serde_json::json!({ "error": format!("{e:?}") }),
        ScVal::ContractInstance(_) | ScVal::LedgerKeyNonce(_) => Value::String(format!("{v:?}")),
    }
}

fn big(n: u128) -> Value {
    u64::try_from(n).map(|n| Value::Number(Number::from(n))).unwrap_or_else(|_| Value::String(n.to_string()))
}

pub(crate) fn address_string(a: &ScAddress) -> String {
    match a {
        ScAddress::Account(AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(b)))) => {
            stellar_strkey::ed25519::PublicKey(*b).to_string()
        }
        ScAddress::Contract(c) => stellar_strkey::Contract(c.0 .0).to_string(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn symbol_roundtrip() {
        let spec = Spec::default();
        let v = to_scval(&json!("claude"), &ScSpecTypeDef::Symbol, &spec).unwrap();
        assert_eq!(to_json(&v), json!("claude"));
    }

    #[test]
    fn numbers_from_strings() {
        let spec = Spec::default();
        let v = to_scval(&json!("42"), &ScSpecTypeDef::U32, &spec).unwrap();
        assert_eq!(v, ScVal::U32(42));
        let big = to_scval(&json!("170141183460469231731687303715884105727"), &ScSpecTypeDef::I128, &spec).unwrap();
        assert_eq!(to_json(&big), json!("170141183460469231731687303715884105727"));
        let small = to_scval(&json!(-5), &ScSpecTypeDef::I128, &spec).unwrap();
        assert_eq!(to_json(&small), json!(-5));
    }

    #[test]
    fn address_roundtrip() {
        let spec = Spec::default();
        let c = stellar_strkey::Contract([9; 32]).to_string();
        let v = to_scval(&json!(c), &ScSpecTypeDef::Address, &spec).unwrap();
        assert_eq!(to_json(&v), json!(c));
    }
}
