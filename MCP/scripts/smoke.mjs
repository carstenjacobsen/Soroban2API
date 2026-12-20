// Smoke test: starts the MCP server, lists tools and optionally calls one.
// Usage: SOROBAN2API_URL=http://127.0.0.1:8080 node scripts/smoke.mjs [tool] [jsonArgs]
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { fileURLToPath } from "node:url";

const transport = new StdioClientTransport({
  command: "node",
  args: [fileURLToPath(new URL("../dist/index.js", import.meta.url))],
  env: { ...process.env },
  stderr: "inherit",
});
const client = new Client({ name: "smoke", version: "0" });
await client.connect(transport);
const { tools } = await client.listTools();
for (const t of tools) {
  console.log(`- ${t.name}${t.annotations?.readOnlyHint ? "" : "  [write]"}  (${Object.keys(t.inputSchema.properties ?? {}).join(", ")})`);
}
const [tool, args] = process.argv.slice(2);
if (tool) {
  const res = await client.callTool({ name: tool, arguments: args ? JSON.parse(args) : {} });
  console.log(`\n${tool} ->`, res.isError ? "ERROR" : "ok");
  for (const c of res.content) console.log(c.text);
}
await client.close();
