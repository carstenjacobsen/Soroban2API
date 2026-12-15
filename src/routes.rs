//! Turning `contractmeta!()` entries into HTTP routes.
//!
//! Two equivalent forms:
//!
//! ```ignore
//! // key = path,              val = "METHOD [function]"
//! contractmeta!(key = "hello/:to", val = "GET");                 // GET /hello/:to -> hello(to)
//! contractmeta!(key = "users/:id/balance", val = "GET balance");  // explicit function name
//!
//! // key = "METHOD path",     val = "[function]"
//! contractmeta!(key = "GET /polls/:id", val = "get_poll");
//! contractmeta!(key = "DELETE /polls/:id", val = "close_poll");
//! ```
//!
//! `contractmeta!` allows each key only once, so the second form is the one to
//! use when several methods share a path.
//!
//! * `:name` (or `{name}`) path segments bind the function argument of the
//!   same name.
//! * Without an explicit function, the first literal path segment names it.
//! * Meta entries that aren't routes (e.g. the SDK's own `rsver`) are ignored.

use anyhow::{bail, Result};
use serde::Serialize;

use crate::contract::Spec;

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE"];

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub method: String,
    /// The path as declared, e.g. `/hello/:to`.
    pub path: String,
    pub function: String,
    pub path_params: Vec<String>,
    /// Arguments not bound by the path: taken from the JSON body or the query string.
    pub other_params: Vec<String>,
}

impl Route {
    /// The path in axum's syntax (`/hello/{to}`), optionally under a prefix.
    pub fn axum_path(&self, prefix: &str) -> String {
        let segments: Vec<String> = self
            .path
            .trim_start_matches('/')
            .split('/')
            .map(|s| match param_name(s) {
                Some(p) => format!("{{{p}}}"),
                None => s.to_string(),
            })
            .collect();
        format!("{prefix}/{}", segments.join("/"))
    }
}

fn param_name(segment: &str) -> Option<&str> {
    segment
        .strip_prefix(':')
        .or_else(|| segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
}

/// Parses one meta entry. `Ok(None)` means "not a route" (silently skipped);
/// `Err` means "looks like a route but is invalid" (reported).
pub fn parse_route(key: &str, val: &str, spec: &Spec) -> Result<Option<Route>> {
    let is_method = |s: &str| METHODS.contains(&s.to_ascii_uppercase().as_str());
    let (method, raw_path, explicit_fn) = match key.trim().split_once(char::is_whitespace) {
        // key = "METHOD path", val = "[function]"
        Some((m, path)) if is_method(m) => (m.to_ascii_uppercase(), path.trim(), val.split_whitespace().next()),
        // key = "path", val = "METHOD [function]"
        _ => {
            let mut parts = val.split_whitespace();
            match parts.next() {
                Some(m) if is_method(m) => (m.to_ascii_uppercase(), key.trim(), parts.next()),
                _ => return Ok(None),
            }
        }
    };

    let path = format!("/{}", raw_path.trim_matches('/'));
    let mut path_params = Vec::new();
    let mut first_literal = None;
    for segment in path.trim_start_matches('/').split('/') {
        match param_name(segment) {
            Some(p) if p.is_empty() => bail!("{method} {path}: empty path parameter"),
            Some(p) => path_params.push(p.to_string()),
            None if segment.is_empty() => bail!("{method} {path}: empty path segment"),
            None => {
                first_literal.get_or_insert_with(|| segment.to_string());
            }
        }
    }

    let Some(function) = explicit_fn.or(first_literal.as_deref()) else {
        bail!("{method} {path}: no function name (add a literal path segment or `{method} <function>`)");
    };
    let Some(spec_fn) = spec.functions.get(function) else {
        bail!("{method} {path}: contract has no function `{function}`");
    };
    let inputs: Vec<String> = spec_fn.inputs.iter().map(|i| i.name.to_utf8_string_lossy()).collect();
    for p in &path_params {
        if !inputs.contains(p) {
            bail!("{method} {path}: `:{p}` is not an argument of `{function}` (arguments: {inputs:?})");
        }
    }
    let other_params = inputs.into_iter().filter(|i| !path_params.contains(i)).collect();

    Ok(Some(Route { method, path, function: function.to_string(), path_params, other_params }))
}

/// Builds every route declared in the contract meta, logging the invalid ones.
pub fn build_routes(meta: &[(String, String)], spec: &Spec) -> Vec<Route> {
    meta.iter()
        .filter_map(|(k, v)| match parse_route(k, v, spec) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("skipping route: {e:#}");
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ContractInfo;

    fn hello_spec() -> Spec {
        ContractInfo::from_wasm(include_bytes!(
            "../contracts/hello/target/wasm32v1-none/release/hello.wasm"
        ))
        .unwrap()
        .spec
    }

    #[test]
    fn hello_route() {
        let r = parse_route("hello/:to", "GET", &hello_spec()).unwrap().unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/hello/:to");
        assert_eq!(r.function, "hello");
        assert_eq!(r.path_params, vec!["to"]);
        assert!(r.other_params.is_empty());
        assert_eq!(r.axum_path(""), "/hello/{to}");
        assert_eq!(r.axum_path("/{__contract}"), "/{__contract}/hello/{to}");
    }

    #[test]
    fn explicit_function_and_braces() {
        let r = parse_route("/greet/{to}", "get hello", &hello_spec()).unwrap().unwrap();
        assert_eq!(r.function, "hello");
        assert_eq!(r.axum_path(""), "/greet/{to}");
    }

    #[test]
    fn method_in_key_form() {
        let spec = hello_spec();
        let r = parse_route("GET /greet/:to", "hello", &spec).unwrap().unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), r.function.as_str()), ("GET", "/greet/:to", "hello"));
        // Function defaults to the first literal segment here too.
        let r = parse_route("post /hello/:to", "", &spec).unwrap().unwrap();
        assert_eq!((r.method.as_str(), r.function.as_str()), ("POST", "hello"));
    }

    #[test]
    fn skips_non_routes_and_rejects_bad_ones() {
        let spec = hello_spec();
        assert!(parse_route("rsver", "1.94.1", &spec).unwrap().is_none());
        assert!(parse_route("hello/:id", "GET", &spec).is_err()); // no `id` argument
        assert!(parse_route("nope/:to", "GET", &spec).is_err()); // no `nope` function
    }
}
