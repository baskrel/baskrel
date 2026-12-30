# Staff MCP HTTP contract

`baskrel-mcp-http` accepts protocol `2026-07-28`. Each supported call has one JSON request and one JSON response. The adapter handles `server/discover`, `tools/list` and `tools/call`. It omits legacy initialization, notifications, subscriptions and streamed responses.

## Resource and request

For the example resource `https://shop.example.com/staff/mcp`, public resource metadata is available at `GET /.well-known/oauth-protected-resource/staff/mcp`. The protected resource accepts `POST /staff/mcp` with no query string. Authentication applies even to discovery. Scope is `staff`.

A list request carries the following JSON body.

```json
{
  "jsonrpc": "2.0",
  "id": "n",
  "method": "tools/list",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}
```

| Header | Contract |
| --- | --- |
| `Authorization` | One bearer credential validated by the host. Extraction checks syntax only. |
| `Content-Type` | `application/json` |
| `Accept` | Explicitly accepts both `application/json` and `text/event-stream`. |
| `MCP-Protocol-Version` | Matches the version in `params._meta`. |
| `MCP-Method` | Matches the body method, here `tools/list`. |
| `MCP-Name` | For `tools/call`, matches `params.name`. |
| `Origin` | Optional for native clients. If present, exactly matches a configured HTTPS origin. |

## Limits

| Input | Limit |
| --- | --- |
| Request body | 64 KiB |
| Headers | 96 entries and 16 KiB total names and values |
| JSON-RPC ID | Integer or string of up to 256 bytes |
| Metadata and argument nesting | Depth 16 each |
| Registry integer argument | Positive integer in integer notation, at most 9,007,199,254,740,991 |

Duplicate JSON keys, parameter headers beginning `Mcp-Param-` and inconsistent mirrors are rejected. Tool inputs are flat required fields of booleans, bounded strings or positive integers. Available tools and field permissions depend on the current staff profile.

## Response interpretation

A missing or invalid token produces HTTP 401 with a challenge pointing to protected resource metadata. A disallowed origin produces 403. A GET at the tool resource produces 405. The application uses `unavailable` when required state cannot be read. Responses disable caching. A successful proposal containing `{"status":"approval_required"}` represents a pending command.

[Staff tool arguments](staff-tools.md) · [Prompts for your assistant](../prompts.md) · [Operational events](events.md) · [HTTP binding tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp-http/tests/boundary.rs) · [Connect a staff assistant](../../how-to/operations/staff-mcp.md)
