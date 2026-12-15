extern crate std;

use super::*;
use soroban_sdk::{symbol_short, testutils::{Address as _, Ledger}, vec, Env};

fn setup() -> (Env, PollsContractClient<'static>, Address) {
    let env = Env::default();
    env.mock_all_auths();
    let id = env.register(PollsContract, ());
    let client = PollsContractClient::new(&env, &id);
    let creator = Address::generate(&env);
    (env, client, creator)
}

fn new_poll(env: &Env, client: &PollsContractClient, creator: &Address) -> u32 {
    client.create_poll(
        creator,
        &String::from_str(env, "Best smart contract language?"),
        &vec![env, symbol_short!("rust"), symbol_short!("solidity"), symbol_short!("move")],
        &None,
    )
}

#[test]
fn create_vote_and_results() {
    let (env, client, creator) = setup();
    let id = new_poll(&env, &client, &creator);
    assert_eq!(id, 1);

    let (a, b, c) = (Address::generate(&env), Address::generate(&env), Address::generate(&env));
    client.vote(&id, &a, &symbol_short!("rust"), &Some(5));
    client.vote(&id, &b, &symbol_short!("move"), &None);
    let tally = client.vote(&id, &c, &symbol_short!("rust"), &None);
    assert_eq!(tally.get(symbol_short!("rust")), Some(6));

    let r = client.results(&id);
    assert_eq!(r.total_weight, 7);
    assert_eq!(r.outcome, Outcome::Leading(symbol_short!("rust"), 6));
    assert_eq!(client.get_poll(&id).voters, 3);
    assert_eq!(client.ballot(&id, &a).unwrap().weight, 5);
    assert_eq!(client.ballot(&id, &creator), None);

    let d = Address::generate(&env);
    client.vote(&id, &d, &symbol_short!("move"), &Some(5));
    assert_eq!(client.results(&id).outcome, Outcome::Tie(6));
}

#[test]
fn errors() {
    let (env, client, creator) = setup();
    let id = new_poll(&env, &client, &creator);
    let voter = Address::generate(&env);

    assert_eq!(client.try_get_poll(&99).unwrap_err(), Ok(PollError::NotFound.into()));
    assert_eq!(client.try_vote(&id, &voter, &symbol_short!("cobol"), &None).unwrap_err(), Ok(PollError::UnknownOption.into()));
    assert_eq!(client.try_vote(&id, &voter, &symbol_short!("rust"), &Some(101)).unwrap_err(), Ok(PollError::InvalidWeight.into()));
    client.vote(&id, &voter, &symbol_short!("rust"), &None);
    assert_eq!(client.try_vote(&id, &voter, &symbol_short!("move"), &None).unwrap_err(), Ok(PollError::AlreadyVoted.into()));
    assert_eq!(client.try_close_poll(&id, &voter).unwrap_err(), Ok(PollError::NotCreator.into()));
    let dup = vec![&env, symbol_short!("a"), symbol_short!("a")];
    assert_eq!(
        client.try_create_poll(&creator, &String::from_str(&env, "?"), &dup, &None).unwrap_err(),
        Ok(PollError::TooFewOptions.into())
    );
}

#[test]
fn closing() {
    let (env, client, creator) = setup();
    let id = new_poll(&env, &client, &creator);
    env.ledger().set_timestamp(1_000);
    assert_eq!(client.close_poll(&id, &creator).status, Status::Closed(1_000));
    let voter = Address::generate(&env);
    assert_eq!(client.try_vote(&id, &voter, &symbol_short!("rust"), &None).unwrap_err(), Ok(PollError::PollClosed.into()));

    // A poll past its deadline reads as closed.
    let id2 = client.create_poll(&creator, &String::from_str(&env, "?"), &vec![&env, symbol_short!("y"), symbol_short!("n")], &Some(60));
    env.ledger().set_timestamp(1_060);
    assert_eq!(client.get_poll(&id2).status, Status::Closed(1_060));
}

#[test]
fn listing() {
    let (env, client, creator) = setup();
    for _ in 0..3 {
        new_poll(&env, &client, &creator);
    }
    client.close_poll(&2, &creator);
    let ids = |v: Vec<Poll>| v.iter().map(|p| p.id).collect::<std::vec::Vec<_>>();
    assert_eq!(ids(client.list_polls(&None, &None, &None)), [3, 2, 1]);
    assert_eq!(ids(client.list_polls(&Some(1), &Some(1), &None)), [2]);
    assert_eq!(ids(client.list_polls(&None, &None, &Some(true))), [3, 1]);
}
