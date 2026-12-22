-- Capture attempts keep a NULL parent. A refund links back to an allocation.
ALTER TABLE baskrel_payments.attempts RENAME COLUMN capture_reference TO provider_reference;
ALTER TABLE baskrel_payments.attempts ADD COLUMN capture_id numeric(20,0)
    REFERENCES baskrel_payments.events(payment_id);
ALTER INDEX baskrel_payments.one_pending_capture RENAME TO one_pending_payment;
