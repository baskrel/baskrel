-- Additive migration: multi-unit issuance, multi-card order redemption,
-- expiry and claim metadata, and enforced tax-exempt/post-tax invariants.

ALTER TABLE baskrel_gift_cards.cards
    DROP CONSTRAINT cards_store_paid_reference_key,
    ADD COLUMN issuance_index integer NOT NULL DEFAULT 0 CHECK (issuance_index >= 0),
    ADD COLUMN issued_count integer NOT NULL DEFAULT 1 CHECK (issued_count >= 1 AND issuance_index < issued_count),
    ADD COLUMN tax_exempt boolean NOT NULL DEFAULT true CHECK (tax_exempt = true),
    ADD COLUMN post_tax_tender boolean NOT NULL DEFAULT true CHECK (post_tax_tender = true),
    ADD COLUMN expires_at bigint NULL CHECK (expires_at IS NULL OR expires_at > 0),
    ADD COLUMN recipient_claim_ref text NULL CHECK (recipient_claim_ref IS NULL OR length(recipient_claim_ref) BETWEEN 1 AND 128),
    ADD UNIQUE (store, paid_reference, issuance_index);

-- Drop dependent foreign keys before widening primary keys from (store, order_id)
-- to (store, order_id, card_id).
ALTER TABLE baskrel_gift_cards.refunds
    DROP CONSTRAINT refunds_store_order_id_fkey;

ALTER TABLE baskrel_gift_cards.completions
    DROP CONSTRAINT completions_store_order_id_fkey;

ALTER TABLE baskrel_gift_cards.reservations
    ADD COLUMN reserve_request_key text NULL,
    DROP CONSTRAINT reservations_pkey,
    ADD PRIMARY KEY (store, order_id, card_id);

CREATE INDEX IF NOT EXISTS reservations_store_card_id_idx
    ON baskrel_gift_cards.reservations (store, card_id);

ALTER TABLE baskrel_gift_cards.completions
    ADD COLUMN card_id bigint,
    ADD COLUMN transition_request_key text NULL;

UPDATE baskrel_gift_cards.completions c
   SET card_id = r.card_id
  FROM baskrel_gift_cards.reservations r
 WHERE r.store = c.store AND r.order_id = c.order_id;

ALTER TABLE baskrel_gift_cards.completions
    ALTER COLUMN card_id SET NOT NULL,
    DROP CONSTRAINT completions_pkey,
    ADD PRIMARY KEY (store, order_id, card_id),
    ADD FOREIGN KEY (store, order_id, card_id)
        REFERENCES baskrel_gift_cards.reservations (store, order_id, card_id);

ALTER TABLE baskrel_gift_cards.refunds
    ADD COLUMN card_id bigint,
    ADD COLUMN refund_request_key text NULL;

UPDATE baskrel_gift_cards.refunds f
   SET card_id = r.card_id
  FROM baskrel_gift_cards.reservations r
 WHERE r.store = f.store AND r.order_id = f.order_id;

ALTER TABLE baskrel_gift_cards.refunds
    ALTER COLUMN card_id SET NOT NULL,
    ADD FOREIGN KEY (store, order_id, card_id)
        REFERENCES baskrel_gift_cards.completions (store, order_id, card_id);

CREATE INDEX ON baskrel_gift_cards.refunds (store, order_id, card_id);
