ALTER TABLE baskrel_pos.basket_lines
    ADD COLUMN selection jsonb CHECK (
        selection IS NULL OR (line_kind = 'catalog' AND jsonb_typeof(selection) = 'object')
    );

-- Discount validation on retry can outlive the counter basket.
ALTER TABLE baskrel_pos.sales
    ADD COLUMN basket_terms jsonb CHECK (
        basket_terms IS NULL OR (basket_id IS NOT NULL AND jsonb_typeof(basket_terms) = 'object')
    );
