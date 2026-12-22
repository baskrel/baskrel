# Staff OAuth credentials in PostgreSQL

Use this adapter with [staff persistence](../baskrel-access-postgres/README.md) to bind OAuth credentials to live staff sessions. Run both migrations using the migration role. No trigger, listener or background service is required.

## Transaction contract

Call these functions only inside `baskrel_access_postgres::run` or the corresponding passkey transaction. Use the same locked store, transaction and access authority for the entire operation. Sample trusted time after acquiring the lock. Construct `Scope` from server configuration with the exact issuer and resource. Never derive it from the request Host header or unvalidated form values.

1. After authentication and independent consent, call `issue` for the fresh session, immutable registered client ID, exact registered redirect and decoded S256 challenge. One family belongs to one session. The code expires at the earlier of one minute or session expiry.
2. Authenticate the confidential client first. Use `exchange` with the validated client, redirect and SHA-256 digest of the PKCE verifier. If the callback fails validation before exchange, use `reject_code` with the authenticated client and validated resource. A wrong redirect or verifier consumes the grant only within its original store, client, issuer and resource. A code replay revokes the family. See [RFC 6749 §4.1.2](https://www.rfc-editor.org/rfc/rfc6749.html#section-4.1.2).
3. Use `refresh` after authenticating the client again. Rotation replaces both tokens atomically. Retain spent refresh digests until expiry to detect even a much older replay. Two concurrent refreshes of the same credential leave the family unusable after both commit. See [RFC 9700 §4.14](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.14). Access lasts at most five minutes. Both credentials stop working at session expiry. The session cannot gain time through rotation.
4. For each resource request, call `authenticate`. Check that the resolved client is still registered and permitted. Authorize every operation through the registry or domain in the same callback. The client binding records who received the token. Anyone who obtains a bearer token can present it until expiry or revocation. Protect transport, clients and logging accordingly.
5. End the session on handover. After a confirmed profile switch issue a new grant for the replacement session with fresh PKCE. Session loss through sign-out, switching, revocation or recovery invalidates both tokens immediately via live session resolution. Schedule `prune` for expired grants and spent digests under the store lock.

**Commit `Ok(None)`** from token operations as a denial. Converting it to an error inside the callback rolls back replay revocation. Propagate storage errors. Release codes, tokens and successful operation results only after the outer commit. On uncertain exchange or rotation, restart authorization with fresh credentials. Avoid duplicate refresh requests.

Admission controls, client revocation, validated scope, account lifecycle, grant consent and restricted audit of protocol failures belong to the trusted adapter. Use finite staff session lifetimes. Limit input sizes and throttle requests before opening a transaction. Never log codes, credentials, verifier material, raw forms or database diagnostics to clients.

## Restricted revocation audit

Pause older grant writers before applying [migration 0002](migrations/0002_revocations.sql). Run `migrate` with the migration role before enabling new writers. The migration adds a random UUID to existing and new credential families. Allow time for the table rewrite. Grant the runtime role only `INSERT` on `baskrel_oauth.revocations`. Reserve reads for restricted audit roles and manage retention separately from credential pruning.

The same transaction deletes the family and spent credentials and records one event with its independent `family_ref`, store, client, trusted millisecond time and reason. A rejected initial callback or verifier records `code_binding_mismatch`. Reusing a redeemed code or spent refresh records `code_replay` or `refresh_replay`. Unknown credentials and repeated deliveries after revocation create no event. A failed transaction rolls back both the event and revocation. Return the same generic grant denial to clients on every committed rejection. Keep the reference and reason private.

Run `scripts/check-postgres.sh -p baskrel-oauth-postgres` for disposable database tests.
