# Contributing to Baskrel Core

Start with a concrete workflow and the smallest crate that can support it. Describe the expected result, a failure case and how you will verify both. Use fictional examples. For confidential reports, follow [the security policy](SECURITY.md).

For a pull request, fork [baskrel/baskrel](https://github.com/baskrel/baskrel), create a branch from the latest `main` and submit the change against `main`. CI runs for pull requests.

1. Reproduce the behaviour in a failing test. Cover a meaningful boundary such as a duplicate command, a stale observation or a denied action. Run the focused test first.
2. Make the smallest change that passes. Keep pricing and business rules in Rust. Separate transport and persistence from domain decisions. Keep store policies, credentials, data and provider integrations in the application.
3. Run the [workspace checks](README.md#verify-changes). Exercise the consuming workflow with synthetic inputs. Use disposable databases. Never attach real receipts, exports, logs, private links or access tokens.
4. Update the relevant guide, examples and tool descriptions. For a new public workflow, include a question a user can ask and verify it through [guide search and read](tools/guide-mcp/README.md). Document migration steps and compatibility risks. Changes to shipped source, manifests, migrations or the version also need an [upgrade note](docs/upgrades/README.md).
5. Use Conventional Commits and open a pull request describing the workflow, tests and remaining limitations. Link the issue and explain any changes to rounding, permissions or replay handling.

Keep Cargo registry publishing disabled. Source contributions should exclude build artifacts and bundled third-party code.
