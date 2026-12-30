# Connect guide search to an MCP client

Give your coding assistant read-only access to Baskrel’s public product guides. The local server reads Markdown from the Core checkout at startup. It needs Python 3.9 or newer and a client that supports the Model Context Protocol (MCP) over standard input and output.

## Ask your assistant

This needs guide search. [Register the server](#register-the-server) first. Every word in a search must appear on one page, so ask about one topic at a time.

```text
Search the Baskrel guide for how to import a WooCommerce CSV. Read the page and tell me which products my file may contain. Cite the heading.
```

```text
Search the Baskrel guide for a lost connection. What should a store check before asking for payment again? Cite the page ID and heading.
```

```text
Search the Baskrel guide for how to update Baskrel. List the checks to run before I upgrade my shop.
```

The server covers the overview, products, checkout, company buying, invoices and email, SEO, staff and shopping assistants, stable interfaces and updates.

## Check the public collection

From the Core repository root, confirm Python can load the reviewed pages.

```sh
python3 -I -B tools/guide-mcp/guide.py --export-public
```

Expect JSON with a `pages` array containing `core/public/checkout`. The collection comes from the [public guide directory](https://github.com/baskrel/baskrel/tree/main/docs/guide/public). It covers selected product workflows. It does not index this entire website or query live stores.

## Register the server

For Codex, run this command from the same directory.

```sh
codex mcp add baskrel-guide -- python3 -I -B "$PWD/tools/guide-mcp/guide.py"
```

For another client, choose a local stdio server, set the executable to `python3`, and supply these three arguments separately. Replace the final argument with the absolute path to the script.

```json
["-I", "-B", "/absolute/path/to/baskrel/tools/guide-mcp/guide.py"]
```

Keep the public process separate from private guide collections. Every client connected to a process can read its entire collection.

## Verify search and reading

Reconnect the client and ask the [lost connection question](#ask-your-assistant). Expect a reference to **Handle an interruption** on `core/public/checkout`. The answer should mention checking the original payment attempt with the provider.

If the answer lacks a citation, try the tools directly.

| Tool | Arguments |
| --- | --- |
| `guide_read` | `{"id":"index"}` |
| `guide_search` | `{"query":"lost connection","limit":3}` |
| `guide_read` | `{"id":"core/public/checkout"}` |

If a search returns nothing, shorten the query. All words must occur on one page. Restart the process after changing guides or switching revisions.

For live staff or shopping tools, see [agent permissions](../explanation/permissions.md).
