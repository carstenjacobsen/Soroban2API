#!/usr/bin/env node
/**
 * Soroban2API MCP server.
 *
 * Connects to a running Soroban2API instance, reads its route list
 * (`GET /_routes`) and exposes every contract route as an MCP tool:
 *
 *   GET  /polls/:id         -> tool `get_poll`   { id }
 *   POST /polls/:id/votes   -> tool `vote`       { id, voter, option, weight }
 *
 * GET routes are reads (simulated, free). POST/PUT/PATCH/DELETE routes are
 * writes: Soroban2API signs and submits them with its own key, and this server
 * returns the result together with the transaction hash.
 *
 * Configuration (environment variables):
 *   SOROBAN2API_URL   base URL of Soroban2API (default http://127.0.0.1:8080)
 *   SOROBAN2API_READ_ONLY=1   expose only GET routes
 *   SOROBAN2API_TIMEOUT_MS    per-request timeout (default 60000; writes wait for a ledger)
 */
import { McpServer, type RegisteredTool } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";

import { Soroban2Api, type Route, type RouteListing, toolNameFor, isWrite } from "./api.js";

const VERSION = "0.1.0";
const BASE_URL = process.env.SOROBAN2API_URL ?? "http://127.0.0.1:8080";
const READ_ONLY = /^(1|true|yes)$/i.test(process.env.SOROBAN2API_READ_ONLY ?? "");
const TIMEOUT_MS = Number(process.env.SOROBAN2API_TIMEOUT_MS ?? 60_000);

const api = new Soroban2Api(BASE_URL, TIMEOUT_MS);

const INSTRUCTIONS = `Tools for a Soroban smart contract served over HTTP by Soroban2API (${BASE_URL}).
Each contract route is one tool, named after the contract function it calls.
Read tools (HTTP GET) only simulate the call: free, nothing is signed.
Write tools (POST/PUT/PATCH/DELETE) submit a real Stellar transaction signed by Soroban2API's key, which pays the fee; they take ~5 s and return the transaction hash. Confirm with the user before calling a write tool unless they already asked for that action.
Argument JSON shapes: Symbol/String -> "text"; integers -> number (u128/i128 that don't fit 64 bits -> decimal string); Bytes/BytesN -> hex string; Address -> "G..." or "C..." (or "signer" for Soroban2API's signing account); Option<T> -> value or null/omitted; Vec/tuple -> array; Map with Symbol/String keys -> object; struct -> object; enum unit variant -> "Name"; enum tuple variant -> {"Name": value}.
Amounts in the payments example are stroops (1 XLM = 10,000,000).
If a call fails, the error names the HTTP status: 400 bad argument, 403 needs another account's signature, 422 contract error (named, e.g. "AlreadyVoted"), 501 Soroban2API is read-only, 502 RPC problem.
Call soroban2api_refresh after Soroban2API is (re)started or serves another contract.`;

const server = new McpServer(
  { name: "soroban2api", version: VERSION },
  { capabilities: { tools: { listChanged: true } }, instructions: INSTRUCTIONS },
);

/** Route tools currently registered, keyed by tool name. */
let routeTools = new Map<string, RegisteredTool>();
let listing: RouteListing | null = null;
let lastError: string | null = null;

const contractParam = z
  .string()
  .describe("Contract address (C...) to call. Soroban2API is serving a WASM hash, so every call names the contract.");

function describeRoute(route: Route, wasmMode: boolean): string {
  const kind = isWrite(route)
    ? "WRITE: submits a signed Stellar transaction (costs a fee, ~5 s). Returns the function's result and the transaction hash."
    : "Read: simulated, free, nothing is signed.";
  const args = [...route.path_params, ...route.other_params];
  const lines = [
    `Calls contract function \`${route.function}(${args.join(", ")})\` via ${route.method} ${wasmMode ? "/{contract}" : ""}${route.path}.`,
    kind,
  ];
  if (route.other_params.length) {
    lines.push(`Optional-looking arguments (${route.other_params.join(", ")}) may still be required by the contract; omitted Option<T> arguments are None.`);
  }
  return lines.join("\n");
}

function schemaFor(route: Route, wasmMode: boolean): Record<string, z.ZodTypeAny> {
  const shape: Record<string, z.ZodTypeAny> = {};
  if (wasmMode) shape.contract = contractParam;
  for (const p of route.path_params) {
    shape[p] = z
      .union([z.string(), z.number(), z.boolean(), z.array(z.any()), z.record(z.string(), z.any())])
      .describe(`Path argument \`${p}\` of ${route.function}() (required).`);
  }
  for (const p of route.other_params) {
    shape[p] = z.any().optional().describe(`Argument \`${p}\` of ${route.function}(), sent in the ${route.method === "GET" ? "query string" : "JSON body"}.`);
  }
  return shape;
}

function text(value: unknown): string {
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}

/** Fetches `/_routes` and (re)registers one tool per route. */
async function loadRoutes(): Promise<string> {
  try {
    listing = await api.routes();
    lastError = null;
  } catch (e) {
    lastError = e instanceof Error ? e.message : String(e);
    for (const t of routeTools.values()) t.remove();
    routeTools = new Map();
    listing = null;
    server.sendToolListChanged();
    return `Could not read routes from ${BASE_URL}: ${lastError}`;
  }

  for (const t of routeTools.values()) t.remove();
  routeTools = new Map();

  const wasmMode = "wasm" in listing.target;
  const skipped: string[] = [];
  for (const route of listing.routes) {
    if (READ_ONLY && isWrite(route)) {
      skipped.push(`${route.method} ${route.path}`);
      continue;
    }
    let name = toolNameFor(route);
    if (routeTools.has(name) || name.startsWith("soroban2api_")) name = `${name}_${route.method.toLowerCase()}`;
    const write = isWrite(route);
    const tool = server.registerTool(
      name,
      {
        title: `${route.method} ${route.path}`,
        description: describeRoute(route, wasmMode),
        inputSchema: schemaFor(route, wasmMode),
        annotations: {
          readOnlyHint: !write,
          destructiveHint: route.method === "DELETE",
          idempotentHint: !write || route.method === "PUT" || route.method === "DELETE",
          openWorldHint: true,
        },
      },
      async (args: Record<string, unknown>) => {
        const { contract, ...rest } = args;
        const res = await api.call(route, rest, wasmMode ? String(contract ?? "") : undefined);
        if (!res.ok) {
          return {
            isError: true,
            content: [{ type: "text" as const, text: `HTTP ${res.status}: ${text(res.body)}` }],
          };
        }
        const content = [{ type: "text" as const, text: text(res.body) }];
        if (res.txHash) {
          content.push({ type: "text" as const, text: `Transaction hash: ${res.txHash}` });
        }
        return { content, structuredContent: { result: res.body, ...(res.txHash ? { tx_hash: res.txHash } : {}) } };
      },
    );
    routeTools.set(name, tool);
  }
  server.sendToolListChanged();

  const target = "contract" in listing.target ? `contract ${listing.target.contract}` : "WASM hash (pass `contract` to each tool)";
  return [
    `Soroban2API at ${BASE_URL} serves ${target}.`,
    `Tools: ${[...routeTools.keys()].join(", ") || "(none)"}`,
    skipped.length ? `Hidden (read-only mode): ${skipped.join(", ")}` : "",
  ]
    .filter(Boolean)
    .join("\n");
}

server.registerTool(
  "soroban2api_routes",
  {
    title: "List Soroban2API routes",
    description: "Shows the contract Soroban2API is serving and every HTTP route with its contract function and arguments.",
    annotations: { readOnlyHint: true, openWorldHint: true },
  },
  async () => {
    if (!listing) {
      return { isError: true, content: [{ type: "text" as const, text: `Not connected to Soroban2API at ${BASE_URL}: ${lastError ?? "routes not loaded"}. Start it (cargo run in the Soroban2API folder) and call soroban2api_refresh.` }] };
    }
    return { content: [{ type: "text" as const, text: text(listing) }] };
  },
);

server.registerTool(
  "soroban2api_refresh",
  {
    title: "Reload Soroban2API routes",
    description: "Re-reads the route list from Soroban2API and rebuilds the contract tools. Use after Soroban2API was started, restarted, or switched to another contract.",
    annotations: { readOnlyHint: true, openWorldHint: true },
  },
  async () => {
    const msg = await loadRoutes();
    return { isError: listing === null, content: [{ type: "text" as const, text: msg }] };
  },
);

server.registerTool(
  "soroban2api_request",
  {
    title: "Raw Soroban2API request",
    description: "Sends any HTTP request to Soroban2API, for routes not covered by a tool. Non-GET methods submit a signed, fee-paying Stellar transaction.",
    inputSchema: {
      method: z.enum(["GET", "POST", "PUT", "PATCH", "DELETE"]),
      path: z.string().describe("Path with values filled in and optional query string, e.g. /polls/1/results or /payments?limit=5"),
      body: z.record(z.string(), z.any()).optional().describe("JSON body for non-GET requests"),
    },
    annotations: { readOnlyHint: false, destructiveHint: true, openWorldHint: true },
  },
  async ({ method, path, body }) => {
    const res = await api.raw(method, path, body);
    const content = [{ type: "text" as const, text: `HTTP ${res.status}\n${text(res.body)}` }];
    if (res.txHash) content.push({ type: "text" as const, text: `Transaction hash: ${res.txHash}` });
    return { isError: !res.ok, content };
  },
);

async function main() {
  const startup = await loadRoutes();
  // stdout is the MCP channel: log to stderr only.
  console.error(`[soroban2api-mcp] ${startup}`);
  await server.connect(new StdioServerTransport());
}

main().catch((e) => {
  console.error("[soroban2api-mcp] fatal:", e);
  process.exit(1);
});
