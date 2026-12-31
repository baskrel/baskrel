-- Store-scoped order attribution fields and write-through header projection.
-- Existing rows from prior releases start with summary_revision = -1 until
-- backfilled in Rust via rebuild_order_summary().

ALTER TABLE baskrel_orders.orders
    ADD COLUMN store_id bigint NOT NULL DEFAULT 1,
    ADD COLUMN customer_id bigint,
    ADD COLUMN order_number text COLLATE "C",
    ADD COLUMN channel text COLLATE "C",
    ADD COLUMN summary_revision bigint NOT NULL DEFAULT -1,
    ADD COLUMN status text NOT NULL DEFAULT 'open',
    ADD COLUMN updated_ms bigint NOT NULL DEFAULT 0,
    ADD COLUMN completed_ms bigint,
    ADD COLUMN cancelled_ms bigint,
    ADD COLUMN net_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN tax_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN gross_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN captured_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN refunded_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN net_captured_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN balance_minor bigint NOT NULL DEFAULT 0,
    ADD COLUMN has_pending_capture boolean NOT NULL DEFAULT false,
    ADD COLUMN has_pending_refund boolean NOT NULL DEFAULT false,
    ADD COLUMN line_count integer NOT NULL DEFAULT 1;

UPDATE baskrel_orders.orders
SET updated_ms = accepted_ms;

ALTER TABLE baskrel_orders.orders
    ADD CONSTRAINT orders_store_id_check CHECK (store_id > 0),
    ADD CONSTRAINT orders_customer_id_check CHECK (customer_id IS NULL OR customer_id > 0),
    ADD CONSTRAINT orders_order_number_check CHECK (
        order_number IS NULL
        OR (
            btrim(order_number) = order_number
            AND octet_length(order_number) BETWEEN 1 AND 128
            AND order_number !~ '[[:cntrl:]]'
        )
    ),
    ADD CONSTRAINT orders_channel_check CHECK (
        channel IS NULL
        OR (
            btrim(channel) = channel
            AND octet_length(channel) BETWEEN 1 AND 64
            AND channel !~ '[[:cntrl:]]'
        )
    ),
    ADD CONSTRAINT orders_summary_revision_check CHECK (
        summary_revision = revision OR summary_revision = -1
    ),
    ADD CONSTRAINT orders_status_check CHECK (status IN ('open', 'cancelled', 'completed')),
    ADD CONSTRAINT orders_updated_ms_check CHECK (updated_ms >= accepted_ms),
    ADD CONSTRAINT orders_completed_ms_check CHECK (
        completed_ms IS NULL OR completed_ms >= accepted_ms
    ),
    ADD CONSTRAINT orders_cancelled_ms_check CHECK (
        cancelled_ms IS NULL OR cancelled_ms >= accepted_ms
    ),
    ADD CONSTRAINT orders_net_minor_check CHECK (net_minor >= 0),
    ADD CONSTRAINT orders_tax_minor_check CHECK (tax_minor >= 0),
    ADD CONSTRAINT orders_gross_minor_check CHECK (gross_minor = net_minor + tax_minor),
    ADD CONSTRAINT orders_captured_minor_check CHECK (captured_minor >= 0),
    ADD CONSTRAINT orders_refunded_minor_check CHECK (refunded_minor >= 0),
    ADD CONSTRAINT orders_net_captured_minor_check CHECK (
        net_captured_minor >= 0
        AND net_captured_minor::numeric = captured_minor::numeric - refunded_minor::numeric
    ),
    ADD CONSTRAINT orders_balance_minor_check CHECK (
        balance_minor::numeric = gross_minor::numeric - net_captured_minor::numeric
    ),
    ADD CONSTRAINT orders_line_count_check CHECK (line_count > 0),
    ADD CONSTRAINT orders_completed_status_timestamp_check CHECK (
        (status = 'completed') = (completed_ms IS NOT NULL)
    ),
    ADD CONSTRAINT orders_cancelled_status_timestamp_check CHECK (
        (status = 'cancelled') = (cancelled_ms IS NOT NULL)
    ),
    ADD CONSTRAINT orders_single_pending_payment_check CHECK (
        NOT (has_pending_capture AND has_pending_refund)
    ),
    ADD CONSTRAINT orders_completed_le_updated_check CHECK (
        completed_ms IS NULL OR completed_ms <= updated_ms
    ),
    ADD CONSTRAINT orders_cancelled_le_updated_check CHECK (
        cancelled_ms IS NULL OR cancelled_ms <= updated_ms
    );

ALTER TABLE baskrel_orders.orders
    ALTER COLUMN store_id DROP DEFAULT,
    ALTER COLUMN summary_revision DROP DEFAULT,
    ALTER COLUMN status DROP DEFAULT,
    ALTER COLUMN updated_ms DROP DEFAULT,
    ALTER COLUMN net_minor DROP DEFAULT,
    ALTER COLUMN tax_minor DROP DEFAULT,
    ALTER COLUMN gross_minor DROP DEFAULT,
    ALTER COLUMN captured_minor DROP DEFAULT,
    ALTER COLUMN refunded_minor DROP DEFAULT,
    ALTER COLUMN net_captured_minor DROP DEFAULT,
    ALTER COLUMN balance_minor DROP DEFAULT,
    ALTER COLUMN has_pending_capture DROP DEFAULT,
    ALTER COLUMN has_pending_refund DROP DEFAULT,
    ALTER COLUMN line_count DROP DEFAULT;

CREATE UNIQUE INDEX orders_store_order_number
    ON baskrel_orders.orders (store_id, order_number)
    WHERE order_number IS NOT NULL;

CREATE INDEX orders_store_accepted
    ON baskrel_orders.orders (store_id, accepted_ms DESC, order_id DESC);

CREATE INDEX orders_store_status_accepted
    ON baskrel_orders.orders (store_id, status, accepted_ms DESC, order_id DESC);

CREATE INDEX orders_store_customer_accepted
    ON baskrel_orders.orders (store_id, customer_id, accepted_ms DESC, order_id DESC)
    WHERE customer_id IS NOT NULL;

CREATE INDEX orders_store_channel_accepted
    ON baskrel_orders.orders (store_id, channel, accepted_ms DESC, order_id DESC)
    WHERE channel IS NOT NULL;

CREATE INDEX orders_store_open_unpaid
    ON baskrel_orders.orders (store_id, currency, accepted_ms, order_id)
    WHERE status = 'open'
      AND captured_minor = 0
      AND gross_minor > 0
      AND NOT has_pending_capture;

CREATE INDEX orders_unbackfilled
    ON baskrel_orders.orders (order_id)
    WHERE summary_revision = -1;
