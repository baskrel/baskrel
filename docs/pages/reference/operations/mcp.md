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

## Answer an Ask prompt

For legacy handlers, `Incoming::parse` rejects form replies with HTTP 400 and `-32602`, even on a decline. Use `Gateway::mcp_with_policy` for adopted stores. Custom handlers opting into `Incoming::parse_with_forms` must check `Rpc::answer()` **before** ordinary dispatch. Resume only the exact authorized prompt. Never handle a decline as a fresh tool call.

Advertise `{"elicitation":{"form":{}}}` in `params._meta["io.modelcontextprotocol/clientCapabilities"]` for the original call and every reply. An empty elicitation object also supports forms. Absent or URL-only support gives HTTP 400 with `-32021` on Ask. No question is staged for an unsupported call.

When `resultType` is `input_required`, show `inputRequests.confirm.params.message` as text. Ask the person to answer the required boolean `proceed` without a preselected value. Repeat `tools/call` with the original name, arguments and headers, a **new** JSON-RPC ID and these additional fields inside `params`. Replace the sample state with the returned opaque value.

```json
{
  "requestState": "state1",
  "inputResponses": {"confirm":{"action":"accept","content":{"proceed":true}}}
}
```

Only `accept` and boolean `true` together authorize that step. False, `{"action":"decline"}` or `{"action":"cancel"}` declines it. A `confirmed` tool argument is invalid. A question such as “Show the balance change for order 820?” discloses no amount. After acceptance, a new question can show the proposed amounts. Answer it with its own state and another fresh ID.

## Retry a change

Keep the same opaque `request_key` across a mutation, its approval steps and retries. Its binding includes the original store, actor, client, session, tool and canonical arguments. RPC IDs distinguish messages. The server’s decimal `command_id` identifies the business operation. Never use credentials or customer data in a key.

A matching retry can return a pending decision or an authorized completed receipt. A changed input, spent prompt, expired request or switched profile cannot execute. Pending steps share a deadline of at most two minutes, capped by session expiry. The gateway retains at most 64 issued RPC ID digests per keyed interaction, reserving one slot for a write prompt after a disclosure. A fresh answer is still possible at the bound. Avoid polling by reissuing Ask prompts.

## Collect a Passkey result

A policy gateway returns `approval_required` with a public `reference`. The independently authenticated [store site](../../how-to/operations/passkeys.md) handles review and proof. Call `requests.result` with that 64-character hexadecimal reference in the original session.

| Response | Meaning |
| --- | --- |
| `approval_required` | Still waiting. No protected result is available. |
| Approved read or preview | One delivery after checking live permissions and exact data. A stale result is discarded. |
| `read_approved` | Permission to show the proposal. Resume the original mutation with its unchanged key and a fresh RPC ID for the write step. |
| `committed` and `command_id` | Local write receipt. An optional `provider` value of `pending` indicates outstanding work. Absence does not imply settlement. |

A policy edit invalidates old references, including its own. Retry that mutation with the original key to recover its receipt. Keep state, references and proofs out of logs.

## Response interpretation

A missing or invalid token produces HTTP 401 with a challenge pointing to protected resource metadata. A disallowed origin produces 403. A GET at the tool resource produces 405. The application uses `unavailable` when required state cannot be read. Responses disable caching. A legacy proposal with `{"status":"approval_required"}` also awaits independent review.

[Staff tool arguments](staff-tools.md) · [Prompts for your assistant](../prompts.md) · [Operational events](events.md) · [HTTP binding tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp-http/tests/boundary.rs) · [Connect a staff assistant](../../how-to/operations/staff-mcp.md)
