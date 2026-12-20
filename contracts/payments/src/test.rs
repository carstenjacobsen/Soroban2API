extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Env,
};

struct Setup {
    env: Env,
    client: PaymentsContractClient<'static>,
    alice: Address,
    bob: Address,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    let xlm = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
    let id = env.register(PaymentsContract, (xlm.clone(),));
    let client = PaymentsContractClient::new(&env, &id);
    let (alice, bob) = (Address::generate(&env), Address::generate(&env));
    StellarAssetClient::new(&env, &xlm).mint(&alice, &(500 * STROOPS_PER_XLM));
    Setup { env, client, alice, bob }
}

#[test]
fn send_moves_xlm_and_records_payment() {
    let Setup { env, client, alice, bob } = setup();
    env.ledger().set_timestamp(1_700_000_000);
    let id = client.send(&alice, &bob, &25_000_000, &Some(String::from_str(&env, "coffee")));
    assert_eq!(id, 1);
    // send() required the sender's authorization (env.auths() covers the last call only).
    assert_eq!(env.auths()[0].0, alice);
    assert_eq!(client.balance(&alice).stroops, 4_975_000_000);
    assert_eq!(client.balance(&bob).xlm, String::from_str(&env, "2.5"));

    let p = client.get_payment(&1);
    assert_eq!((p.from, p.to, p.amount), (alice.clone(), bob.clone(), 25_000_000));
    assert_eq!(p.memo, Some(String::from_str(&env, "coffee")));
    assert_eq!(p.timestamp, 1_700_000_000);
}

#[test]
fn listing_pages_newest_first() {
    let Setup { env: _, client, alice, bob } = setup();
    for amount in 1..=5 {
        client.send(&alice, &bob, &amount, &None);
    }
    let page = client.list_payments(&None, &None);
    assert_eq!(page.total, 5);
    let amounts = |page: PaymentPage| page.payments.iter().map(|p| p.amount).collect::<std::vec::Vec<_>>();
    assert_eq!(amounts(page), [5, 4, 3, 2, 1]);
    assert_eq!(amounts(client.list_payments(&Some(1), &Some(2))), [4, 3]);
    assert_eq!(amounts(client.list_payments(&Some(5), &None)), std::vec::Vec::<i128>::new());
}

#[test]
fn errors() {
    let Setup { env, client, alice, bob } = setup();
    let err = |e: PaymentError| Ok(e.into());
    assert_eq!(client.try_send(&alice, &bob, &0, &None).unwrap_err(), err(PaymentError::InvalidAmount));
    assert_eq!(client.try_send(&alice, &alice, &1, &None).unwrap_err(), err(PaymentError::SelfPayment));
    let long = String::from_str(&env, &"x".repeat(65));
    assert_eq!(client.try_send(&alice, &bob, &1, &Some(long)).unwrap_err(), err(PaymentError::MemoTooLong));
    // Exactly the limit is fine; one stroop more is refused.
    client.send(&alice, &bob, &MAX_AMOUNT, &None);
    assert_eq!(client.try_send(&alice, &bob, &(MAX_AMOUNT + 1), &None).unwrap_err(), err(PaymentError::AmountTooLarge));
    // The limit is checked before the balance.
    let poor = Address::generate(&env);
    assert_eq!(client.try_send(&poor, &bob, &(MAX_AMOUNT + 1), &None).unwrap_err(), err(PaymentError::AmountTooLarge));
    assert_eq!(client.try_send(&poor, &bob, &1, &None).unwrap_err(), err(PaymentError::InsufficientBalance));
    assert_eq!(client.try_get_payment(&99).unwrap_err(), err(PaymentError::NotFound));
}

#[test]
fn xlm_formatting() {
    let env = Env::default();
    let f = |s: i128| format_xlm(&env, s);
    assert_eq!(f(0), String::from_str(&env, "0"));
    assert_eq!(f(1), String::from_str(&env, "0.0000001"));
    assert_eq!(f(99_961_899_193), String::from_str(&env, "9996.1899193"));
    assert_eq!(f(100 * STROOPS_PER_XLM), String::from_str(&env, "100"));
    assert_eq!(f(-25_000_000), String::from_str(&env, "-2.5"));
}
