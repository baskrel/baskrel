-- A missing binding pauses a staff version. It must never fall back to legacy scheduling.
ALTER TABLE baskrel_reports.digest_schedules
    ADD COLUMN staff boolean NOT NULL DEFAULT false,
    ADD COLUMN report_key text COLLATE "C",
    ADD COLUMN report_revision bigint CHECK (report_revision > 0),
    ADD COLUMN author_profile bigint CHECK (author_profile >= -1),
    ADD COLUMN authority bytea CHECK (octet_length(authority) = 32),
    ADD FOREIGN KEY (store, report_key, report_revision)
        REFERENCES baskrel_reports.revisions (store, report_key, revision);

ALTER TABLE baskrel_reports.digest_runs
    ADD COLUMN staff_revision bigint CHECK (staff_revision > 0),
    ADD COLUMN record_digests bytea[] NOT NULL DEFAULT '{}',
    ADD COLUMN delivery_binding bytea CHECK (octet_length(delivery_binding) = 32),
    ADD CONSTRAINT digest_runs_staff_revision_required CHECK (
        staff_revision IS NOT NULL OR (delivery_binding IS NULL AND cardinality(record_digests) = 0)
    );

CREATE INDEX digest_delivery_lookup ON baskrel_reports.digest_runs USING gin (outbox_ids)
    WHERE staff_revision IS NOT NULL;
