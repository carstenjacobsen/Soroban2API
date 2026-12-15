#![no_std]
//! Weighted polls, exposed as a REST API by Soroban2API.
//!
//! The key carries the HTTP method and path; the value names the function.
//! (A key can only appear once per contract, so this form lets GET and DELETE
//! share a path.)

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contractmeta, contracttype,
    panic_with_error, Address, Env, Map, String, Symbol, Vec,
};

contractmeta!(key = "POST /polls", val = "create_poll");
contractmeta!(key = "GET /polls", val = "list_polls");
contractmeta!(key = "GET /polls/:id", val = "get_poll");
contractmeta!(key = "DELETE /polls/:id", val = "close_poll");
contractmeta!(key = "POST /polls/:id/votes", val = "vote");
contractmeta!(key = "GET /polls/:id/results", val = "results");
contractmeta!(key = "GET /polls/:id/ballots/:voter", val = "ballot");

const DAY: u64 = 24 * 60 * 60;
const DEFAULT_DURATION: u64 = 7 * DAY;
const MAX_WEIGHT: u32 = 100;
const MAX_PAGE: u32 = 50;
// TTLs in ledgers (~5s each).
const TTL_THRESHOLD: u32 = 100_000;
const TTL_EXTEND_TO: u32 = 518_400;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum PollError {
    /// No poll with this id.
    NotFound = 1,
    /// The poll is closed and no longer accepts votes.
    PollClosed = 2,
    /// That option is not on the ballot.
    UnknownOption = 3,
    /// This address has already voted in this poll.
    AlreadyVoted = 4,
    /// A poll needs at least two distinct options.
    TooFewOptions = 5,
    /// Only the poll's creator can close it.
    NotCreator = 6,
    /// Vote weight must be between 1 and 100.
    InvalidWeight = 7,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Status {
    Open,
    /// Closed at this ledger timestamp.
    Closed(u64),
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Poll {
    pub id: u32,
    pub creator: Address,
    pub question: String,
    pub options: Vec<Symbol>,
    pub closes_at: u64,
    pub status: Status,
    pub voters: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ballot {
    pub option: Symbol,
    pub weight: u32,
    pub cast_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Results {
    pub poll_id: u32,
    pub status: Status,
    pub tally: Map<Symbol, u32>,
    pub total_weight: u32,
    pub outcome: Outcome,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    NoVotes,
    /// Several options share the top weight.
    Tie(u32),
    /// The leading option and its weight.
    Leading(Symbol, u32),
}

#[contracttype]
enum DataKey {
    NextId,
    Poll(u32),
    Tally(u32),
    Ballot(u32, Address),
}

#[contractevent]
pub struct VoteCast {
    #[topic]
    pub poll_id: u32,
    pub voter: Address,
    pub option: Symbol,
    pub weight: u32,
}

#[contract]
pub struct PollsContract;

#[contractimpl]
impl PollsContract {
    /// Creates a poll and returns its id. `duration_secs` defaults to 7 days.
    pub fn create_poll(
        env: Env,
        creator: Address,
        question: String,
        options: Vec<Symbol>,
        duration_secs: Option<u64>,
    ) -> u32 {
        creator.require_auth();
        let mut tally = Map::new(&env);
        for o in options.iter() {
            tally.set(o, 0u32);
        }
        if tally.len() < 2 || tally.len() != options.len() {
            panic_with_error!(&env, PollError::TooFewOptions);
        }

        let id: u32 = env.storage().instance().get(&DataKey::NextId).unwrap_or(1);
        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_EXTEND_TO);

        let poll = Poll {
            id,
            creator,
            question,
            options,
            closes_at: env.ledger().timestamp() + duration_secs.unwrap_or(DEFAULT_DURATION),
            status: Status::Open,
            voters: 0,
        };
        save(&env, &DataKey::Poll(id), &poll);
        save(&env, &DataKey::Tally(id), &tally);
        id
    }

    /// Newest first. `limit` defaults to 10 (max 50); `open_only` defaults to false.
    pub fn list_polls(env: Env, offset: Option<u32>, limit: Option<u32>, open_only: Option<bool>) -> Vec<Poll> {
        let next: u32 = env.storage().instance().get(&DataKey::NextId).unwrap_or(1);
        let limit = limit.unwrap_or(10).min(MAX_PAGE);
        let mut skip = offset.unwrap_or(0);
        let mut out = Vec::new(&env);
        let mut id = next;
        while id > 1 && out.len() < limit {
            id -= 1;
            let Some(poll) = load_poll(&env, id) else { continue };
            if open_only.unwrap_or(false) && poll.status != Status::Open {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            out.push_back(poll);
        }
        out
    }

    pub fn get_poll(env: Env, id: u32) -> Poll {
        load_poll(&env, id).unwrap_or_else(|| panic_with_error!(&env, PollError::NotFound))
    }

    /// Closes the poll early. Only its creator may do this.
    pub fn close_poll(env: Env, id: u32, caller: Address) -> Poll {
        caller.require_auth();
        let mut poll = Self::get_poll(env.clone(), id);
        if poll.creator != caller {
            panic_with_error!(&env, PollError::NotCreator);
        }
        if poll.status != Status::Open {
            panic_with_error!(&env, PollError::PollClosed);
        }
        poll.status = Status::Closed(env.ledger().timestamp());
        save(&env, &DataKey::Poll(id), &poll);
        poll
    }

    /// Casts a vote with `weight` 1–100 (default 1) and returns the new tally.
    pub fn vote(env: Env, id: u32, voter: Address, option: Symbol, weight: Option<u32>) -> Map<Symbol, u32> {
        voter.require_auth();
        let mut poll = Self::get_poll(env.clone(), id);
        if poll.status != Status::Open {
            panic_with_error!(&env, PollError::PollClosed);
        }
        let weight = weight.unwrap_or(1);
        if weight == 0 || weight > MAX_WEIGHT {
            panic_with_error!(&env, PollError::InvalidWeight);
        }
        let ballot_key = DataKey::Ballot(id, voter.clone());
        if env.storage().persistent().has(&ballot_key) {
            panic_with_error!(&env, PollError::AlreadyVoted);
        }
        let mut tally: Map<Symbol, u32> = env.storage().persistent().get(&DataKey::Tally(id)).unwrap();
        let Some(current) = tally.get(option.clone()) else {
            panic_with_error!(&env, PollError::UnknownOption);
        };
        tally.set(option.clone(), current + weight);
        poll.voters += 1;

        save(&env, &ballot_key, &Ballot { option: option.clone(), weight, cast_at: env.ledger().timestamp() });
        save(&env, &DataKey::Tally(id), &tally);
        save(&env, &DataKey::Poll(id), &poll);
        VoteCast { poll_id: id, voter, option, weight }.publish(&env);
        tally
    }

    pub fn results(env: Env, id: u32) -> Results {
        let poll = Self::get_poll(env.clone(), id);
        let tally: Map<Symbol, u32> = env.storage().persistent().get(&DataKey::Tally(id)).unwrap();
        let mut total_weight = 0;
        let mut outcome = Outcome::NoVotes;
        for (option, w) in tally.iter() {
            total_weight += w;
            outcome = match outcome {
                _ if w == 0 => outcome,
                Outcome::NoVotes => Outcome::Leading(option, w),
                Outcome::Leading(_, best) | Outcome::Tie(best) if w > best => Outcome::Leading(option, w),
                Outcome::Leading(_, best) if w == best => Outcome::Tie(w),
                other => other,
            };
        }
        Results { poll_id: id, status: poll.status, tally, total_weight, outcome }
    }

    /// How `voter` voted, if they did.
    pub fn ballot(env: Env, id: u32, voter: Address) -> Option<Ballot> {
        Self::get_poll(env.clone(), id);
        env.storage().persistent().get(&DataKey::Ballot(id, voter))
    }
}

fn save<V: soroban_sdk::IntoVal<Env, soroban_sdk::Val>>(env: &Env, key: &DataKey, value: &V) {
    let s = env.storage().persistent();
    s.set(key, value);
    s.extend_ttl(key, TTL_THRESHOLD, TTL_EXTEND_TO);
}

/// Loads a poll, reporting it as closed once its deadline has passed.
fn load_poll(env: &Env, id: u32) -> Option<Poll> {
    let mut poll: Poll = env.storage().persistent().get(&DataKey::Poll(id))?;
    if poll.status == Status::Open && env.ledger().timestamp() >= poll.closes_at {
        poll.status = Status::Closed(poll.closes_at);
    }
    Some(poll)
}

#[cfg(test)]
mod test;
