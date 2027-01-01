-- Presence records opt-in. Keep a tombstone after revocation.
CREATE TABLE baskrel_orders.guest_tracking (
    order_id bigint PRIMARY KEY REFERENCES baskrel_orders.order_contacts(order_id),
    access_hash bytea CHECK (octet_length(access_hash) = 32),
    expires_ms bigint NOT NULL,
    proof_hash bytea CHECK (octet_length(proof_hash) = 32),
    proof_expires_ms bigint,
    CHECK ((proof_hash IS NULL) = (proof_expires_ms IS NULL))
);
