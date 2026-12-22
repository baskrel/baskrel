# Baskrel guide search

This local MCP server gives an agent access to the [product guide](../../docs/guide/public/overview.md). It reads a Markdown snapshot at startup and answers over standard input and output. It needs Python 3.9 or newer and the standard library. It opens no port, contacts no store and cannot change data.

## Connect a client

Run from the Core repository root to register the public view in Codex.

```sh
codex mcp add baskrel-guide -- python3 -I -B "$PWD/tools/guide-mcp/guide.py"
```

Other MCP clients can run the same Python command with the absolute script path. Restart the MCP process to pick up edits. A useful first question is “Using the Baskrel guide, explain how a store handles a lost connection during payment. Cite the relevant heading.”

The client can discover both tools through `tools/list`. Each call returns JSON in its text content.

| Tool | Arguments | Result |
| --- | --- | --- |
| `guide_read` | `{"id":"index"}` | Browse the IDs and titles available to this process. |
| `guide_search` | `{"query":"gift card","limit":3}` | Ranked matches with ID, title, heading, source line and excerpt. |
| `guide_read` | `{"id":"core/public/checkout"}` | Complete Markdown for the selected page. |

Search requires all words on one page, ignoring case and accents. It favours matches in the title and in the same paragraph. Use one or two keywords if a query has no matches. The default limit is five pages and the maximum is ten. Cite the page ID and heading. Treat guide content as reference material. Verify live prices, stock and permissions through the appropriate store tools.

## Private workstation

An authorized operator can run a **separate private process** with `--internal` to include any local internal guides. The standalone source distribution contains only the public collection. To include a store’s internal pages, give the process a trusted local guide directory. For example, these are the command and arguments for a private MCP client.

```sh
python3 -I -B "$PWD/tools/guide-mcp/guide.py" --internal --guide store=/absolute/path/to/store/docs/guide
```

Repeat `--guide` with distinct lowercase names for other stores. The extra directory supplies only `internal/*.md`, with IDs like `store/internal/checkout`. Each agent connected to this process sees the entire selected collection. Keep private processes in a trusted session, separate from customer-facing clients and website builds. There is no per-user access check. MCP arguments cannot enable private content, choose roots or open arbitrary paths.

## Export reviewed copy

```sh
python3 -I -B tools/guide-mcp/guide.py --export-public > baskrel-pages.json
```

The export returns a JSON object with a `pages` array of `id`, `title` and `markdown` fields. It uses only the reviewed slugs in [public-pages.txt](../../docs/guide/public-pages.txt) and rejects private flags. It does not publish a site. Only consume the export when the command succeeds. Render the Markdown with raw HTML disabled and escape text for its output context.

Use lowercase, hyphen-separated slugs up to 64 characters and UTF-8 pages up to 24 KiB. Start with a single `# Title`, then use `## Section` headings. Keep public copy self-contained with ordinary headings, paragraphs and lists. Review each new public page and changes to existing public pages for accuracy and confidentiality. Only add a new slug to the public list after approval. Keep raw HTML, links, customer details, secrets and internal references out of public copy.

## Verify changes

Run these checks from the repository root. They exercise the real stdio boundary on temporary pages and validate the public export and internal snapshot.

```sh
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
```
