-- Widen the allowed set without rewriting approved or pending grants.
ALTER TABLE baskrel_companies.requests
    DROP CONSTRAINT requests_permissions_check,
    ADD CONSTRAINT requests_permissions_check CHECK (
        array_ndims(permissions) = 1
        AND array_lower(permissions, 1) = 1
        AND cardinality(permissions) BETWEEN 1 AND 5
        AND array_position(permissions, NULL) IS NULL
        AND permissions <@ ARRAY['approve_orders', 'buy', 'manage_members', 'view_company_orders', 'view_invoices']::text[]
        AND (cardinality(permissions) < 2 OR permissions[1] < permissions[2])
        AND (cardinality(permissions) < 3 OR permissions[2] < permissions[3])
        AND (cardinality(permissions) < 4 OR permissions[3] < permissions[4])
        AND (cardinality(permissions) < 5 OR permissions[4] < permissions[5])
    );

ALTER TABLE baskrel_companies.memberships
    DROP CONSTRAINT memberships_permissions_check,
    ADD CONSTRAINT memberships_permissions_check CHECK (
        array_ndims(permissions) = 1
        AND array_lower(permissions, 1) = 1
        AND cardinality(permissions) BETWEEN 1 AND 5
        AND array_position(permissions, NULL) IS NULL
        AND permissions <@ ARRAY['approve_orders', 'buy', 'manage_members', 'view_company_orders', 'view_invoices']::text[]
        AND (cardinality(permissions) < 2 OR permissions[1] < permissions[2])
        AND (cardinality(permissions) < 3 OR permissions[2] < permissions[3])
        AND (cardinality(permissions) < 4 OR permissions[3] < permissions[4])
        AND (cardinality(permissions) < 5 OR permissions[4] < permissions[5])
    );
