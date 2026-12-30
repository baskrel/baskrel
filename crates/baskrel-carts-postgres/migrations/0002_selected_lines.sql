ALTER TABLE baskrel_carts.lines
    ADD COLUMN line_id numeric(20,0) CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    ADD COLUMN position bigint CHECK (position > 0),
    ADD COLUMN selection jsonb CHECK (jsonb_typeof(selection) = 'object');

WITH ordered AS (
    SELECT cart_id, variant, row_number() OVER (PARTITION BY cart_id ORDER BY variant) AS position
    FROM baskrel_carts.lines
)
UPDATE baskrel_carts.lines AS l
SET line_id = l.variant, position = ordered.position
FROM ordered WHERE l.cart_id = ordered.cart_id AND l.variant = ordered.variant;

ALTER TABLE baskrel_carts.lines
    ALTER COLUMN position SET NOT NULL,
    DROP CONSTRAINT lines_pkey,
    ADD PRIMARY KEY (cart_id, line_id),
    ADD UNIQUE (cart_id, position);
