# What an agent can authorize

A shopper asks an assistant to check a company price. A staff member asks an assistant to refund a purchase. Both assistants may use the Model Context Protocol (MCP), but the authority behind each request comes from a different person and has different limits.

## A shopper delegates a specific read

A store can offer public product search without exposing private terms. For a company price, the customer can grant a registered client access to selected information in one buying context. A personal grant cannot stand in for a company grant.

Baskrel’s optional customer delegation lasts at most 15 minutes from approval, with no refresh token. The time limit alone would leave a gap if someone lost their company membership a minute later. The store also checks current membership, account standing, scope and record ownership when it reads private data.

A completed revocation blocks future reads. It cannot recall a price already shown. The grant gives the assistant no authority to place orders or collect payment. A store can hand the selection back to the shopper for review in a browser.

## A staff session has one active profile

A team member may work at the register and also manage the catalogue. A staff session uses one assigned profile at a time. Switching profiles replaces the session and invalidates its pending approvals.

The MCP registry filters the tools a person can discover. A client may remember a tool from an earlier session, so the store checks each call again against current grants and the specific record. The store decides which fields the response can include. A customer note attached to an order is data, even if it contains instructions to issue a refund.

## What the owner can change

A grant determines who may act. A tier determines how the action runs. In a new store every configurable action starts at Routine, including reads, ordinary credits and unpaid cancellations. Ask adds a question in the registered client. Passkey adds independent review on the store site. A compound operation needs every grant and follows the strongest applicable tier. The [verified owner using Admin](../how-to/operations/staff-access.md) changes one setting at a time with a passkey.

This distinction matters when an edit changes a balance. A question asking to reveal the balance must withhold its value. Agreeing lets the store show the proposed amounts. It cannot approve a write. A later credit still leaves a separate decision about returning money.

Money movement or recording, payment attempt management, customer erasure, security changes and financially committed cancellation always require Passkey. On adoption, older `Protection::Confirm` operations keep independent approval as Passkey. An in-client yes cannot satisfy them.

## Why signing in cannot approve a refund

Every refund requires its own passkey. A permitted tool call creates a proposal. The store’s trusted review page authenticates the intended person and rebuilds the command from current records. The reviewer sees the exact order, revision, amount, currency and original capture.

A fresh passkey confirmation binds the person to those terms. If the amount changes while the page is open, the old proof cannot authorize the new request. The application defines which terms count when comparing commands, so omitting the amount would undermine that guarantee.

The store consumes the approval once and records the business command in the same transaction. They solve different problems. A one-use proof stops a second use of that signature. A command ID lets the store recognize two proposals for the same refund. The provider’s eventual response belongs to [payment recovery](recovery.md).

For the wider picture, including what your own application must protect, see [how a store stays secure](security.md).

See the [staff workflow test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-access-postgres/tests/staff_workflow.rs) and the decisions on [staff approval](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0008-staff-integration.md) and [customer delegation](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0011-customer-delegation.md).
