/** HTTP client for a running Soroban2API instance. */

export interface Route {
  method: string;
  /** As declared in the contract, e.g. `/polls/:id/votes`. */
  path: string;
  function: string;
  path_params: string[];
  /** Arguments taken from the JSON body (writes) or query string (reads). */
  other_params: string[];
}

export interface RouteListing {
  target: { contract: string } | { wasm: string };
  routes: Route[];
}

export interface CallResult {
  ok: boolean;
  status: number;
  body: unknown;
  txHash?: string;
}

const TX_HASH_HEADER = "x-stellar-tx-hash";

export const isWrite = (r: Route) => r.method !== "GET";

/** Tool name for a route: the contract function, made MCP-safe. */
export function toolNameFor(r: Route): string {
  return r.function.replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 64);
}

/** Path and query values: strings as-is, everything else as JSON (`[1,2,3]`, `true`). */
function encodeValue(v: unknown): string {
  return typeof v === "string" ? v : JSON.stringify(v);
}

export class Soroban2Api {
  private readonly base: string;

  constructor(baseUrl: string, private readonly timeoutMs: number) {
    this.base = baseUrl.replace(/\/+$/, "");
  }

  async routes(): Promise<RouteListing> {
    const res = await this.fetch("GET", "/_routes");
    if (!res.ok) throw new Error(`GET /_routes answered ${res.status}: ${JSON.stringify(res.body)}`);
    const listing = res.body as RouteListing;
    if (!listing || !Array.isArray(listing.routes)) throw new Error("unexpected /_routes response (is this Soroban2API?)");
    return listing;
  }

  /** Calls a route with the tool's arguments. `contract` is the path prefix in WASM-hash mode. */
  async call(route: Route, args: Record<string, unknown>, contract?: string): Promise<CallResult> {
    const segments = route.path
      .replace(/^\/+/, "")
      .split("/")
      .map((seg) => {
        const name = seg.startsWith(":") ? seg.slice(1) : seg.startsWith("{") && seg.endsWith("}") ? seg.slice(1, -1) : null;
        if (name === null) return seg;
        const v = args[name];
        if (v === undefined || v === null) throw new Error(`missing path argument \`${name}\``);
        return encodeURIComponent(encodeValue(v));
      });
    let path = "/" + segments.join("/");
    if (contract !== undefined) {
      if (!contract) throw new Error("missing `contract` (C... address)");
      path = `/${encodeURIComponent(contract)}${path}`;
    }

    const rest: Record<string, unknown> = {};
    for (const p of route.other_params) {
      if (args[p] !== undefined) rest[p] = args[p];
    }

    if (isWrite(route)) {
      return this.fetch(route.method, path, rest);
    }
    const qs = new URLSearchParams();
    for (const [k, v] of Object.entries(rest)) {
      if (v !== null) qs.set(k, encodeValue(v));
    }
    const q = qs.toString();
    return this.fetch("GET", q ? `${path}?${q}` : path);
  }

  raw(method: string, path: string, body?: Record<string, unknown>): Promise<CallResult> {
    return this.fetch(method, path.startsWith("/") ? path : `/${path}`, method === "GET" ? undefined : (body ?? {}));
  }

  private async fetch(method: string, path: string, body?: unknown): Promise<CallResult> {
    let res: Response;
    try {
      res = await fetch(this.base + path, {
        method,
        headers: body === undefined ? undefined : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (e) {
      const cause = e instanceof Error ? ((e.cause as Error | undefined)?.message ?? e.message) : String(e);
      return { ok: false, status: 0, body: { error: `could not reach Soroban2API at ${this.base}: ${cause}` } };
    }
    const raw = await res.text();
    let parsed: unknown = raw;
    try {
      parsed = raw ? JSON.parse(raw) : null;
    } catch {
      /* keep text */
    }
    return { ok: res.ok, status: res.status, body: parsed, txHash: res.headers.get(TX_HASH_HEADER) ?? undefined };
  }
}
