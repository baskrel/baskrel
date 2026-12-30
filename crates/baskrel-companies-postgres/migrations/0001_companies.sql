CREATE SCHEMA baskrel_companies;

CREATE TABLE baskrel_companies.companies (
    store bigint NOT NULL CHECK (store > 0),
    company_id bigint NOT NULL CHECK (company_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    standing text NOT NULL CHECK (standing IN ('active', 'suspended')),
    agreement_id bigint CHECK (agreement_id IS NULL OR agreement_id > 0),
    agreement_revision bigint CHECK (agreement_revision IS NULL OR agreement_revision > 0),
    agreement_from_ms bigint,
    agreement_until_ms bigint,
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, company_id),
    CHECK (
        (
            agreement_id IS NULL
            AND agreement_revision IS NULL
            AND agreement_from_ms IS NULL
            AND agreement_until_ms IS NULL
        )
        OR (
            agreement_id IS NOT NULL
            AND agreement_revision IS NOT NULL
            AND agreement_from_ms IS NOT NULL
            AND (agreement_until_ms IS NULL OR agreement_until_ms > agreement_from_ms)
        )
    )
);

CREATE TABLE baskrel_companies.requests (
    store bigint NOT NULL CHECK (store > 0),
    request_id bigint NOT NULL CHECK (request_id > 0),
    company_id bigint NOT NULL CHECK (company_id > 0),
    buyer_person bigint NOT NULL CHECK (buyer_person > 0),
    channel text NOT NULL CHECK (channel IN ('private_invite', 'confidential_request')),
    valid_from_ms bigint NOT NULL,
    valid_until_ms bigint CHECK (valid_until_ms IS NULL OR valid_until_ms > valid_from_ms),
    expires_ms bigint NOT NULL,
    permissions text[] NOT NULL CHECK (
        array_ndims(permissions) = 1
        AND array_lower(permissions, 1) = 1
        AND cardinality(permissions) BETWEEN 1 AND 4
        AND array_position(permissions, NULL) IS NULL
        AND permissions <@ ARRAY['approve_orders', 'buy', 'manage_members', 'view_invoices']::text[]
        AND (cardinality(permissions) < 2 OR permissions[1] < permissions[2])
        AND (cardinality(permissions) < 3 OR permissions[2] < permissions[3])
        AND (cardinality(permissions) < 4 OR permissions[3] < permissions[4])
    ),
    status text NOT NULL CHECK (status IN ('pending', 'approved', 'cancelled')),
    revision bigint NOT NULL CHECK (revision > 0),
    created_by bigint NOT NULL CHECK (created_by > 0),
    created_at_ms bigint NOT NULL CHECK (created_at_ms > 0),
    closed_by bigint CHECK (closed_by IS NULL OR closed_by > 0),
    closed_at_ms bigint CHECK (closed_at_ms IS NULL OR closed_at_ms > 0),
    approval_evidence bigint CHECK (approval_evidence IS NULL OR approval_evidence > 0),
    PRIMARY KEY (store, request_id),
    FOREIGN KEY (store, company_id) REFERENCES baskrel_companies.companies (store, company_id),
    UNIQUE (store, approval_evidence),
    CHECK (expires_ms > created_at_ms),
    CHECK (
        (
            status = 'pending'
            AND closed_by IS NULL
            AND closed_at_ms IS NULL
            AND approval_evidence IS NULL
        )
        OR (
            status = 'approved'
            AND closed_by IS NOT NULL
            AND closed_by <> buyer_person
            AND closed_at_ms IS NOT NULL
            AND approval_evidence IS NOT NULL
        )
        OR (
            status = 'cancelled'
            AND closed_by IS NOT NULL
            AND closed_at_ms IS NOT NULL
            AND approval_evidence IS NULL
        )
    )
);

CREATE TABLE baskrel_companies.approval_evidence (
    store bigint NOT NULL CHECK (store > 0),
    evidence_id bigint NOT NULL CHECK (evidence_id > 0),
    kind text NOT NULL CHECK (kind IN ('bootstrap_manager', 'request_approval')),
    company_id bigint NOT NULL CHECK (company_id > 0),
    request_id bigint CHECK (request_id IS NULL OR request_id > 0),
    buyer_person bigint NOT NULL CHECK (buyer_person > 0),
    actor_person bigint NOT NULL CHECK (actor_person > 0),
    manager_id bigint NOT NULL CHECK (manager_id >= 0),
    manager_revision bigint NOT NULL CHECK (manager_revision >= 0),
    company_revision bigint NOT NULL CHECK (company_revision > 0),
    challenge_sha256 bytea CHECK (challenge_sha256 IS NULL OR octet_length(challenge_sha256) = 32),
    recorded_at_ms bigint NOT NULL CHECK (recorded_at_ms > 0),
    PRIMARY KEY (store, evidence_id),
    FOREIGN KEY (store, company_id) REFERENCES baskrel_companies.companies (store, company_id),
    FOREIGN KEY (store, request_id) REFERENCES baskrel_companies.requests (store, request_id),
    CHECK (actor_person <> buyer_person),
    CHECK (
        (
            kind = 'bootstrap_manager'
            AND request_id IS NULL
            AND manager_id = 0
            AND manager_revision = 0
            AND challenge_sha256 IS NULL
        )
        OR (
            kind = 'request_approval'
            AND request_id IS NOT NULL
            AND manager_id > 0
            AND manager_revision > 0
            AND challenge_sha256 IS NOT NULL
        )
    )
);

ALTER TABLE baskrel_companies.requests
    ADD CONSTRAINT requests_approval_evidence_fk
    FOREIGN KEY (store, approval_evidence)
    REFERENCES baskrel_companies.approval_evidence (store, evidence_id);

CREATE TABLE baskrel_companies.memberships (
    store bigint NOT NULL CHECK (store > 0),
    membership_id bigint NOT NULL CHECK (membership_id > 0),
    company_id bigint NOT NULL CHECK (company_id > 0),
    buyer_person bigint NOT NULL CHECK (buyer_person > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    valid_from_ms bigint NOT NULL,
    valid_until_ms bigint CHECK (valid_until_ms IS NULL OR valid_until_ms > valid_from_ms),
    revoked_at_ms bigint CHECK (revoked_at_ms IS NULL OR revoked_at_ms > 0),
    permissions text[] NOT NULL CHECK (
        array_ndims(permissions) = 1
        AND array_lower(permissions, 1) = 1
        AND cardinality(permissions) BETWEEN 1 AND 4
        AND array_position(permissions, NULL) IS NULL
        AND permissions <@ ARRAY['approve_orders', 'buy', 'manage_members', 'view_invoices']::text[]
        AND (cardinality(permissions) < 2 OR permissions[1] < permissions[2])
        AND (cardinality(permissions) < 3 OR permissions[2] < permissions[3])
        AND (cardinality(permissions) < 4 OR permissions[3] < permissions[4])
    ),
    approval_actor_person bigint NOT NULL CHECK (approval_actor_person > 0),
    approval_manager_id bigint NOT NULL CHECK (approval_manager_id > 0),
    approval_evidence bigint NOT NULL CHECK (approval_evidence > 0),
    approval_at_ms bigint NOT NULL CHECK (approval_at_ms > 0),
    PRIMARY KEY (store, membership_id),
    FOREIGN KEY (store, company_id) REFERENCES baskrel_companies.companies (store, company_id),
    FOREIGN KEY (store, approval_evidence) REFERENCES baskrel_companies.approval_evidence (store, evidence_id),
    UNIQUE (store, approval_evidence),
    CHECK (approval_actor_person <> buyer_person)
);

CREATE INDEX companies_requests_by_company
    ON baskrel_companies.requests (store, company_id, status, request_id);

CREATE INDEX companies_memberships_by_company
    ON baskrel_companies.memberships (store, company_id, membership_id);

CREATE INDEX companies_memberships_by_buyer
    ON baskrel_companies.memberships (store, buyer_person, company_id, membership_id);

CREATE INDEX companies_memberships_by_company_buyer
    ON baskrel_companies.memberships (store, company_id, buyer_person, membership_id);
