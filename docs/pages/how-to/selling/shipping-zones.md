# Route an address to a shipping zone

Use this Core integration to offer a local courier within a postal prefix and a different service elsewhere. The sample Storefront checkout offers pickup only. A delivery integration supplies the zone table, service catalogue and address form. See [how shipping works](../../explanation/shipping.md).

## Review zones through staff tools

Ask to show every zone and exclusion before changing coverage. With `ReadSettings`, call [`shipping.get_settings`](../../reference/operations/staff-tools.md#tax-and-shipping) with `{}`. Save the revision and complete `settings_json`. Check zone order, priorities and all country, region and postal rules. An inaccessible record does not mean no settings exist.

To [replace settings](shipping-rates.md#preview-a-staff-replacement), keep every unchanged rate and exclusion. A removed postal rule can change the winning zone even if every rate stays the same.

## Build the coverage table

In `baskrel_shipping::zones`, give each `Zone` a unique positive ID, numeric priority and at least one `ZoneRule`. A rule contains a two-letter country and optionally a region and postal pattern. Build patterns with `PostalPattern::parse`. Omit a field with `None`.

Use this set to verify that a local exception takes precedence over national shipping.

| ID | Priority | Country | Region | Postal pattern | Intended service area |
| --- | ---: | --- | --- | --- | --- |
| 1 | 1 | CA | Any | Any | National |
| 2 | 2 | CA | QC | Any | Provincial |
| 3 | 3 | CA | Any | `H2*` | Metro |
| 4 | 4 | CA | Any | `H2X*` | Local |
| 5 | 5 | CA | Any | `H2X1Y4` | Special address |

Pass the zones to `ZoneTable::new` before activating the table. If it returns `Invalid`, check IDs, empty rule lists and duplicate rules. For example, `h2x 1y4` and `H2X-1Y4` in the same country and region describe a duplicate even across zones. Changing priority cannot fix a duplicate.

## Prepare the destination

Build a `Destination` from the buyer’s address. Convert omitted optional fields to `None`. Sending an empty string for either optional field fails validation.

| Field | Accepted input | Common correction |
| --- | --- | --- |
| `country` | Exactly two ASCII letters, case insensitive | Trim spaces before passing `CA` |
| `region` | 1–32 ASCII characters after trimming, no control characters | Use the same code as the table. Core converts `qc` to `QC` but cannot translate province names |
| `postal_code` | 1–16 ASCII letters or digits after removing ASCII spaces and hyphens, case insensitive | Reserve a single trailing `*` for a rule with a nonempty prefix. Remove wildcards from customer input by asking for the full code |

An accepted format alone cannot establish that the address exists. Check the street and unit separately before promising delivery.

## Check the winning rule

Call `table.resolve(&destination)` after any address change. Show the selected services and keep `ZoneResolution.matched` for diagnostics.

| Destination in CA | Expected zone | Why |
| --- | ---: | --- |
| QC, H2X 1Y4 | 5 | Exact match |
| QC, H2X 9Z9 | 4 | Longest matching prefix |
| QC, H2A 1A1 | 3 | Shorter metro prefix |
| QC, G1R 4P5 | 2 | Matching region |
| ON, M5V 3L9 | 1 | Country fallback |

For the second address expect `MatchKind::PostalPrefix { len: 3 }`. A postal match outranks the region even though zone 2 has a lower priority number. If the buyer removes the postal code, the same province resolves to zone 2. Removing the province as well leaves zone 1.

To limit local service to QC, set the region on **both** zones 4 and 5. Otherwise the exact match can still win outside QC. Test a missing region with `H2X 1Y4` after making the change. Only the unrestricted metro prefix in zone 3 still matches that postal code.

## Run the table

This program builds the five zones above with `baskrel-shipping` and tries five addresses.

```rust
use baskrel_shipping::zones::{Destination, PostalPattern, Zone, ZoneRule, ZoneTable};

fn main() {
    let rule = |region: Option<&str>, postal: Option<&str>| ZoneRule {
        country: "CA".into(),
        region: region.map(Into::into),
        postal: postal.map(|p| PostalPattern::parse(p).unwrap()),
    };
    let zone = |id: u64, rule| Zone { id, priority: id as u32, rules: vec![rule] };
    let table = ZoneTable::new([
        zone(1, rule(None, None)),
        zone(2, rule(Some("QC"), None)),
        zone(3, rule(None, Some("H2*"))),
        zone(4, rule(None, Some("H2X*"))),
        zone(5, rule(None, Some("H2X1Y4"))),
    ])
    .unwrap();

    let to = |country: &str, region: Option<&str>, postal: Option<&str>| Destination {
        country: country.into(),
        region: region.map(Into::into),
        postal_code: postal.map(Into::into),
    };
    for destination in [
        to("CA", Some("QC"), Some("h2x 1y4")),
        to("CA", Some("QC"), Some("H2X 9Z9")),
        to("CA", Some("QC"), None),
        to("US", None, None),
        to("CA", Some(""), None),
    ] {
        println!("{:?}", table.resolve(&destination));
    }
}
```

```text
Ok(ZoneResolution { zone: 5, matched: PostalExact })
Ok(ZoneResolution { zone: 4, matched: PostalPrefix { len: 3 } })
Ok(ZoneResolution { zone: 2, matched: Region })
Err(Unavailable)
Err(Invalid)
```

The last address has an empty region. Pass `None` instead.

## Save shipping settings in PostgreSQL

Add `baskrel-shipping-postgres` at the same revision as your other Core crates. On a dedicated migration connection, run `baskrel_shipping_postgres::migrate(&mut connection).await?`. The new [settings table](../../reference/data.md#baskrel_shipping) starts empty. Grant readers schema usage and `SELECT` on the table. Reserve `INSERT` and `UPDATE` for authorized editors. Keep your existing rules until you have compared quotes from both sources.

1. Authorize the operator and derive the positive store ID on the server. Build a complete `Settings` with `currency` (for example `*b"CAD"`), `zones`, `rates` and `excluded_classes`. Every rate must reference a zone in that record and use the settings currency.
2. In a `READ COMMITTED` transaction, call `save(&mut tx, store, None, &settings).await?` to create the settings. Commit and keep the returned revision. Use `None` only for creation.
3. In a fresh transaction, call `load(&mut tx, store).await?`. A missing record returns `None`. For a saved record, use `stored.settings` to [quote the basket](shipping-rates.md#quote-from-saved-settings).
4. To replace the entire record, pass `Some(stored.revision)` to `save`. Keep every zone, rate and exclusion you want to retain. Roll back on error. If another editor saved first, expect `Error::Conflict`. Reload and review both edits before resubmitting. After a lost acknowledgement, compare the current settings and revision with the intended change before retrying.

Run the [adapter test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-shipping-postgres/tests/settings.rs) in a [disposable database](../postgres.md). It quotes a Quebec delivery from saved settings, removes the free service and verifies that a stale write cannot restore it.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-shipping-postgres --test settings
```

## Break a tie between overlapping rules

Suppose you keep zone 4 unrestricted and add zone 6 for CA, QC, `H2X*`. Both prefixes match QC, H2X 9Z9. A region condition controls eligibility without increasing the rank. Set zone 6’s priority to 3 to beat zone 4’s priority of 4. If both have priority 4, the lower zone ID wins, so service stays in zone 4. Reordering the table has no effect.

## Handle gaps without offering the wrong service

Separate routing from pricing when diagnosing `Unavailable`.

1. Call `table.resolve(&destination)`. If this returns `Invalid`, ask the buyer to correct malformed fields. If it returns `Unavailable`, the address falls outside coverage. Try a US address against the original table to exercise this path.
2. If resolution succeeds, pass the winning zone to [compute the rates](shipping-rates.md). Expire every rate in zone 5 and retry QC, H2X 1Y4. The address still resolves to 5 and the offer calculation returns `Unavailable`. Add an active service to zone 5 if the address should remain serviceable. Core never borrows one from zone 4.

Run the [zone scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-shipping/tests/zones.rs) from the Core root.

```sh
cargo +stable test --locked -p baskrel-shipping --test zones
```

There is no catch-all zone. Every rule names one country, so add a rule for each country you serve. For other symptoms, see [fix a shipping problem](shipping-troubleshoot.md).
