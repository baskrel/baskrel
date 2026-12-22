# Reporting security issues

Use [GitHub’s private vulnerability reporting form](https://github.com/baskrel/baskrel/security/advisories/new). If the option is missing, ask a maintainer for a confidential channel without describing the issue in public.

Include the affected revision, crate and features, the expected outcome, the observed impact and a minimal reproduction using synthetic data. Keep credentials, production URLs, customer records, provider payloads and real invoices out of reports. Give maintainers time to investigate before publishing details.

For integration reviews, start with [staff authorization](docs/decisions/0007-staff-access.md), [customer delegation](docs/decisions/0011-customer-delegation.md) and [payment recovery](docs/decisions/0003-payment-recovery.md). Each application controls its own deployment, identity checks and enabled operations.
