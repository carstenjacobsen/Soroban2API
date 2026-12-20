#![no_std]
//! XLM payments with an on-chain log, exposed as a REST API by Soroban2API.
//!
//! Deploy with the network's native XLM token contract:
//! `stellar contract deploy --wasm payments.wasm ... -- --xlm <XLM_SAC_ADDRESS>`
//! (`stellar contract id asset --asset native --network testnet` prints it.)
//!
//! Amounts are in stroops: 1 XLM = 10_000_000 stroops.

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contractmeta, contracttype, panic_with_error,
    token::TokenClient, Address, Env, String, Vec,
};

contractmeta!(key = "POST /payments", val = "send");
contractmeta!(key = "GET /payments", val = "list_payments");
contractmeta!(key = "GET /payments/:id", val = "get_payment");
contractmeta!(key = "GET /balance/:account", val = "balance");

const STROOPS_PER_XLM: i128 = 10_000_000;
/// Most a single payment can send: 100 XLM. Hardcoded, since this is a demo.
pub const MAX_AMOUNT: i128 = 10 * STROOPS_PER_XLM;
const MAX_MEMO_LEN: u32 = 64;
const DEFAULT_PAGE: u32 = 20;
const MAX_PAGE: u32 = 50;
// TTLs in ledgers (~5s each): extend to ~30 days whenever an entry is written.
const TTL_THRESHOLD: u32 = 100_000;
const TTL_EXTEND_TO: u32 = 518_400;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum PaymentError {
    /// The amount must be a positive number of stroops (1 XLM = 10,000,000 stroops).
    InvalidAmount = 1,
    /// The sender and the recipient are the same address.
    SelfPayment = 2,
    /// The memo can be at most 64 bytes.
    MemoTooLong = 3,
    /// The sender's XLM balance is lower than the amount.
    InsufficientBalance = 4,
    /// No payment with this id.
    NotFound = 5,
    /// A payment can send at most 100 XLM (1,000,000,000 stroops).
    AmountTooLarge = 6,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Payment {
    pub id: u32,
    pub from: Address,
    pub to: Address,
    /// In stroops.
    pub amount: i128,
    pub memo: Option<String>,
    pub timestamp: u64,
    pub ledger: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentPage {
    /// Number of payments ever recorded.
    pub total: u32,
    /// Newest first.
    pub payments: Vec<Payment>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Balance {
    pub account: Address,
    pub stroops: i128,
    /// The same amount as a decimal string, e.g. "9996.1899193".
    pub xlm: String,
}

#[contracttype]
enum DataKey {
    Xlm,
    Count,
    Payment(u32),
}

#[contractevent]
pub struct PaymentSent {
    #[topic]
    pub from: Address,
    #[topic]
    pub to: Address,
    pub id: u32,
    pub amount: i128,
}

#[contract]
pub struct PaymentsContract;

#[contractimpl]
impl PaymentsContract {
    /// `xlm` is the native XLM Stellar Asset Contract of the network.
    pub fn __constructor(env: Env, xlm: Address) {
        env.storage().instance().set(&DataKey::Xlm, &xlm);
    }

    /// Sends `amount` stroops of XLM (at most [`MAX_AMOUNT`], 100 XLM) from
    /// `from` to `to` (a G... or C... address) and records the payment.
    /// Returns the payment id.
    pub fn send(env: Env, from: Address, to: Address, amount: i128, memo: Option<String>) -> u32 {
        from.require_auth();
        if amount <= 0 {
            panic_with_error!(&env, PaymentError::InvalidAmount);
        }
        if amount > MAX_AMOUNT {
            panic_with_error!(&env, PaymentError::AmountTooLarge);
        }
        if from == to {
            panic_with_error!(&env, PaymentError::SelfPayment);
        }
        if memo.as_ref().is_some_and(|m| m.len() > MAX_MEMO_LEN) {
            panic_with_error!(&env, PaymentError::MemoTooLong);
        }
        let xlm = xlm(&env);
        if xlm.balance(&from) < amount {
            panic_with_error!(&env, PaymentError::InsufficientBalance);
        }
        xlm.transfer(&from, &to, &amount);

        let instance = env.storage().instance();
        let id: u32 = instance.get(&DataKey::Count).unwrap_or(0) + 1;
        instance.set(&DataKey::Count, &id);
        instance.extend_ttl(TTL_THRESHOLD, TTL_EXTEND_TO);

        let payment = Payment {
            id,
            from: from.clone(),
            to: to.clone(),
            amount,
            memo,
            timestamp: env.ledger().timestamp(),
            ledger: env.ledger().sequence(),
        };
        let key = DataKey::Payment(id);
        env.storage().persistent().set(&key, &payment);
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
        PaymentSent { from, to, id, amount }.publish(&env);
        id
    }

    /// Recorded payments, newest first. `limit` defaults to 20 (max 50); page
    /// through all of them with `offset`.
    pub fn list_payments(env: Env, offset: Option<u32>, limit: Option<u32>) -> PaymentPage {
        let total: u32 = env.storage().instance().get(&DataKey::Count).unwrap_or(0);
        let limit = limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE);
        let mut payments = Vec::new(&env);
        let mut id = total.saturating_sub(offset.unwrap_or(0));
        while id > 0 && payments.len() < limit {
            // Entries whose TTL ran out are archived; skip them.
            if let Some(p) = env.storage().persistent().get(&DataKey::Payment(id)) {
                payments.push_back(p);
            }
            id -= 1;
        }
        PaymentPage { total, payments }
    }

    pub fn get_payment(env: Env, id: u32) -> Payment {
        env.storage()
            .persistent()
            .get(&DataKey::Payment(id))
            .unwrap_or_else(|| panic_with_error!(&env, PaymentError::NotFound))
    }

    /// XLM balance of any G... or C... address.
    pub fn balance(env: Env, account: Address) -> Balance {
        let stroops = xlm(&env).balance(&account);
        Balance { xlm: format_xlm(&env, stroops), account, stroops }
    }
}

fn xlm(env: &Env) -> TokenClient<'_> {
    TokenClient::new(env, &env.storage().instance().get(&DataKey::Xlm).unwrap())
}

/// 99961899193 -> "9996.1899193", 25000000 -> "2.5", 0 -> "0".
fn format_xlm(env: &Env, stroops: i128) -> String {
    let mut buf = [0u8; 48];
    let mut i = buf.len();
    let mut push = |b: u8| {
        i -= 1;
        buf[i] = b;
    };
    let (whole, mut frac) = ((stroops / STROOPS_PER_XLM).unsigned_abs(), (stroops % STROOPS_PER_XLM).unsigned_abs());
    if frac > 0 {
        let mut digits = 7;
        while frac % 10 == 0 {
            frac /= 10;
            digits -= 1;
        }
        for _ in 0..digits {
            push(b'0' + (frac % 10) as u8);
            frac /= 10;
        }
        push(b'.');
    }
    let mut w = whole;
    loop {
        push(b'0' + (w % 10) as u8);
        w /= 10;
        if w == 0 {
            break;
        }
    }
    if stroops < 0 {
        push(b'-');
    }
    String::from_bytes(env, &buf[i..])
}

#[cfg(test)]
mod test;
