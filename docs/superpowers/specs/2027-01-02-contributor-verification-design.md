# Contributor verification: two revisions and one local report

## What evidence should a reviewer get?

A contributor needs two different answers: whether a specific picker and Core agree, and whether Core passes its own checks within budget. Keep the [picker comparison](../../../CONTRIBUTING.md#compare-the-grouped-product-picker-with-core) independently runnable. The full verification command should include it only on explicit request with all four inputs. A missing sibling checkout must never silently select a different consumer. Neither check changes a release, store or deployment.

## Compare sources, not installed applications (#168)

The runner checks each Git root, complete HEAD and working tree before building and again before reporting success. It renders an isolated Cargo workspace with path dependencies, copies the selected Core example and seed, and checks the resolved Baskrel manifests with locked Cargo metadata. This catches an unintended registry or Git dependency even when its version matches. Keep the fixture lock separate from shipping manifests and pins ([ADR 0012](../../decisions/0012-compatibility.md)). This assumes trusted sources and build tools, not a sandbox for unknown code.

An in-process Axum request exercises form parsing, occurrence paths, session extensions and conflict pages without a web listener. The host maps sibling occurrences to separate nested picks of the same variant. The original pairs `(2,2) + (3,3)` and swapped pairs `(2,3) + (3,2)` have the same leaf counts. Check the actual pairings, independent demand, edited controls and stored compositions: neither totals nor stock alone detect a lost pairing.

Bind reviews to a session and pass the reviewed authorization and current offer to Core's basket. Change the revision alone, then the amount alone. Require a conflict, unchanged cart and new acceptance each time. Use integer CAD cents ([ADR 0001](../../decisions/0001-scaled-integers.md)). Two 110-cent recipes share a financial line; the loose 50-cent item draws from the same bin.

The runner owns a fresh socket-only cluster and stops it even on assertion failure. The host rebuilds current terms from the synthetic shop for new orders. With one of nine units held elsewhere, the two recipes fit but the loose item does not. Propagate shortage through the transaction owner and check for no order or reservation and no extra held stock. Release the competing hold and retry. Pause the catalogue entry, then replay the exact command without consulting today's offers. Compare the original sale, shared units, total and held quantity ([ADR 0002](../../decisions/0002-postgres.md)). This deterministic contention case complements rather than replaces the workspace's racing checkout tests.

## Separate correctness from measurement (#169)

Use the [existing checks](../../../README.md#verify-changes), [strict documentation build](../../../CONTRIBUTING.md#preview-the-documentation), [bounded fuzz runs](../../../fuzz/README.md) and [CI coverage calculation](../../../.github/workflows/ci.yml). Run release and guide checks, formatting, lint, examples and MCP checks explicitly. Preserve their failures. Keep scratch output separate from other builds and avoid simultaneous local verification and coverage runs.

Warm compilation first. Measure elapsed time for the workspace tests and both disposable PostgreSQL configurations together: all features and orders without default features. Fail above 180 seconds. Coverage instrumentation, warm-up, documentation, optional consumer comparison and fuzzing must not distort that interval. Run coverage separately, excluding `tools/`; compare covered lines against total lines at 90% before rounding. Missing counts or a zero denominator cannot establish a pass.

Report the revision, comparison base, named step outcomes and elapsed times, suite interval, coverage counts and unrounded percentage in a readable summary and machine-readable result. Identify the failed step; distinguish an unrequested consumer comparison from a missing required check. Test failure propagation, omitted steps and values on both sides of each threshold, including a percentage that rounds up to 90%. The local report supplements CI; it neither publishes a badge nor grants release approval.
