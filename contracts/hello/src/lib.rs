#![no_std]
use soroban_sdk::{contract, contractimpl, contractmeta, symbol_short, vec, Env, String, Symbol, Vec};

// Soroban2API routes. The first path segment names the function;
// `:name` segments bind the argument of the same name.
contractmeta!(key = "GET hello/:to", val = "hello"); //   GET /hello/:to -> hello(to)
contractmeta!(key = "POST set/:key", val = "set"); //   POST /set/:key {"value": "..."} -> set(key, value)
contractmeta!(key = "GET get/:key", val = "get"); //    GET /get/:key -> get(key)

/// Keep stored values alive for about 30 days (5s ledgers) after each write.
const TTL_THRESHOLD: u32 = 100_000;
const TTL_EXTEND_TO: u32 = 518_400;

#[contract]
pub struct HelloContract;

#[contractimpl]
impl HelloContract {
    pub fn hello(env: Env, to: Symbol) -> Vec<Symbol> {
        vec![&env, symbol_short!("Hello"), to]
    }

    /// Stores `value` under `key` in persistent storage.
    pub fn set(env: Env, key: Symbol, value: String) {
        let storage = env.storage().persistent();
        storage.set(&key, &value);
        storage.extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
    }

    /// Returns the value stored under `key`, if any.
    pub fn get(env: Env, key: Symbol) -> Option<String> {
        env.storage().persistent().get(&key)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn hello() {
        let env = Env::default();
        let id = env.register(HelloContract, ());
        let client = HelloContractClient::new(&env, &id);
        let to = Symbol::new(&env, "claude");
        assert_eq!(client.hello(&to), vec![&env, symbol_short!("Hello"), to]);
    }

    #[test]
    fn set_and_get() {
        let env = Env::default();
        let id = env.register(HelloContract, ());
        let client = HelloContractClient::new(&env, &id);
        let key = symbol_short!("greeting");
        assert_eq!(client.get(&key), None);

        client.set(&key, &String::from_str(&env, "hi there"));
        assert_eq!(client.get(&key), Some(String::from_str(&env, "hi there")));

        client.set(&key, &String::from_str(&env, "updated"));
        assert_eq!(client.get(&key), Some(String::from_str(&env, "updated")));
    }
}
