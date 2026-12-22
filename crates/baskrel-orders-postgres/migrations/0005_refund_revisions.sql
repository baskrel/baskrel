ALTER TABLE baskrel_orders.revisions DROP CONSTRAINT revisions_kind_check;
ALTER TABLE baskrel_orders.revisions ADD CONSTRAINT revisions_kind_check
    CHECK(kind IN ('reduce','add','return','complete','cancel','payment',
                   'request_capture','resolve_capture','request_refund','resolve_refund'));
