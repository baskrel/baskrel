# Where a shop’s state lives

A merchant edits a headline and the cart stays full. Then they restart the server and the cart empties, yet there is still one less mug on the shelf. These outcomes follow from three different lifetimes in Storefront.

## The project is the shop

The CLI generates an independent Rust application. That project owns its HTML, CSS, product mapping and checkout decisions. The CLI runs the project’s own verification and development commands with the lockfile. Updating the CLI cannot merge a new checkout rule into a shop someone has customized.

A new CLI project starts empty unless you select the sample or supply a CSV. The Storefront checkout selects the sample in `baskrel.toml`. Compose reads that same setting. The [standalone Podman or Docker demo](../how-to/storefront/start.md) runs the embedded sample independently of project files.

The default project uses selected Core libraries for decisions and values. The wider [Core catalogue](../reference/crates.md) is available for integration. A working sample checkout does not imply that customer accounts, taxation, delivery or a payment provider have been installed.

## A browser holds a place in the running shop

Each browser session has a cart, a revision and the last receipt. A live development refresh rereads registered templates and assets without replacing the shop process. A restart loses those sessions. An order number in the address bar alone cannot reopen a private receipt.

The quantity displayed next to a product can mean two things. The online count describes inventory for the channel. The remaining quantity describes how many more this browser could add. Two shoppers can each see the last unit and put it in their baskets. Only the successful checkout consumes it.

## The journal belongs to a particular catalogue

In the [reviewed Storefront version](../reference/storefront.md#reviewed-version), PostgreSQL records accepted pickup orders with the identity of the loaded CSV. At startup the shop subtracts quantities sold from the source counts and continues numbering for that catalogue. Replaying an order against a different file could deduct stock from a different product or from counts that already include the sale.

That is why even changing a description can select a new history. It also explains why a backup must contain the original catalogue bytes as well as the database. If you need routine edits with continuous inventory history, plan [durable stock adjustments](../how-to/products/counts.md) in the store application.

Compose stores its journal in the project’s `orders` volume. A native PostgreSQL preview uses `local/pgdata`. Switching between them changes which journal the shop sees. In memory mode, including the standalone demo, no journal survives a restart. See [check persistence](../how-to/storage.md) or [reproduce a race between two shoppers](../tutorials/last-unit.md).

## Upcoming checkout: one shop per PostgreSQL cluster

The upcoming checkout keeps the shop identity across catalogue edits. Each new durable purchase saves a Core order with the purchased names and a pickup journal entry in one transaction. The two records serve different purposes: Core preserves what the buyer accepted, while only the journal restores stock. A restart therefore deducts the sale once.

Legacy receipts retain their original CSV fingerprint and number. Neither identifies a buyer. The [upgrade](../how-to/storage.md#prepare-the-upcoming-core-checkout) does not turn those receipts into customer orders. Browser sessions still end on restart.
