# Staff passkeys

Eliminate `/wp-login.php` passwords, bolted-on 2FA plugins, and shared staff credentials. `baskrel-passkeys` enforces WebAuthn user verification for both staff sign-in and transaction-bound approvals.

Use a passkey to sign in a staff member or to approve a specific command under the [staff access policy](../../docs/decisions/0007-staff-access.md). See the [ceremony tests](tests/ceremonies.rs) for both workflows.

This optional adapter uses [webauthn-rs](https://docs.rs/webauthn-rs/0.6.3/webauthn_rs/struct.Webauthn.html) for account-first WebAuthn with required user verification. Use a dedicated, canonical HTTPS origin and its exact hostname as the RP ID. Cross-origin frames are refused. By default the credential registry and clock floor live in one process. Clones share both. The optional `persistence` feature lets a trusted storage adapter transfer state between workers.

## Trusted confirmation website

1. Initialize `Passkeys` for the store with a trusted millisecond clock. Install a clone as the verifier for `baskrel_access::Access`. Each ceremony needs an exclusive server deadline at most five minutes ahead. Use a shorter expiry for transaction confirmations, no later than the current pending request's deadline.
2. Begin enrollment only after verifying the person and fresh enrollment authority. Call `start_registration` with the internal person ID and a suitable display label. Send the browser only the options. Store the move-only state under an unpredictable reference bound to the authenticated session. Consume it in `finish_registration`. Recheck enrollment authority under lock before saving.
3. Use `start_login` and `finish_login` to authenticate the person. Verify active staff membership and profile assignment separately. Avoid disclosing which accounts or credentials exist. Keep login and enrollment responses outside MCP.
4. Authenticate the intended reviewer and successfully review a freshly rebuilt command under lock before displaying its permitted fields. Use `Access::review_for_approval` and pass its move-only `Reviewed` result directly to `start_approval`. A raw proposal cannot start a ceremony. A retry requires fresh review. A QR code opens a short-lived lookup page and grants no authority. Protect the page against framing and cross-site request forgery. Require the person's explicit approval of the displayed terms.
5. Call `Approval::respond` with the browser assertion. Use the resulting proof only with `Access::confirm` against fresh locked records. At verification the proof is consumed even on failure. Core enforces the session, deadline, permissions and reviewed command. A normal login assertion cannot stand in for this action. Never expose a verifier, proof or ceremony state as an MCP tool or argument.
6. After independent authorization use `revoke` for a lost credential or `revoke_all` after verified recovery. Both invalidate in-flight ceremonies. A reset requires fresh enrollment. Revoke OAuth access and refresh credentials, sessions and outstanding approvals in the same recovery workflow. Guard the last administrator's recovery path.

## Trusted server storage

The `persistence` feature enables webauthn-rs server-side state serialization. These versioned records require confidential storage with integrity and rollback protection. A storage writer could replace authentication keys. Never accept rows from a client or send them through MCP, a browser, logs or cookies. The codec cannot enforce single-use across workers by itself.

1. Under lock, instantiate a fresh verifier for the exact store, RP and HTTPS origin. Apply the store clock floor with `set_floor`. Use `import_account` for the current person's record. Keep instances and clones within that transaction.
2. Persist `export_account` even at registration start. Store ceremony bytes from `into_storage` under a short-lived, unpredictable reference bound to the authenticated session and intended purpose. Return browser options only after commit.
3. Atomically claim a ceremony once before using `restore_registration`, `restore_login` or `restore_approval`. Keep it consumed even on failure. Reload the latest account, check expiry and generation, and resolve the current pending challenge under lock for approval. Require fresh review if a new approval prompt is needed.
4. Save the updated account with credential counters, check `credential_ids` for RP-wide uniqueness, and persist `last_ms` even on denial. A missing account after full reset requires new enrollment. Reconcile uncertain commits using the original business command ID.

## Before live use

Serialize authorization, credential changes and command acceptance so concurrent revocation cannot leave an executable stale proof. Retain business idempotency across retries. Enforce request size, enrollment count, challenge and attempt limits at the trusted boundary. Audit outcomes without raw assertions, personal details or tokens.

Run `cargo test -p baskrel-passkeys --locked --all-features`. Tests use a software authenticator that simulates local user verification and generates real signatures. Pilot registration, login, confirmation and recovery separately with staff phones, PCs and hardware security keys.
