-- Staff report mail requires a fresh decision after the worker renews its lease.
ALTER TABLE baskrel_mail.outbox ADD COLUMN digest_guard boolean NOT NULL DEFAULT false
    CHECK (NOT digest_guard OR category = 'transactional');
