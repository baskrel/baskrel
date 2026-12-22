ALTER TABLE baskrel_orders.orders ADD COLUMN revision bigint NOT NULL DEFAULT 0 CHECK(revision>=0);
CREATE TABLE baskrel_orders.revisions (
    order_id bigint REFERENCES baskrel_orders.orders,
    revision bigint CHECK(revision>0),
    command_id bigint NOT NULL CHECK(command_id>0),
    actor bigint NOT NULL CHECK(actor>0),
    recorded_ms bigint NOT NULL CHECK(recorded_ms>=0),
    kind text NOT NULL CHECK(kind IN ('reduce','add','return','complete','cancel','payment')),
    reason text CHECK(reason IN ('missing','customer','correction')),
    line_id numeric(20,0) CHECK(line_id BETWEEN 0 AND 18446744073709551615),
    quantity bigint CHECK(quantity>0),
    unit bigint,
    net bigint NOT NULL CHECK(net>=0),
    tax bigint NOT NULL CHECK(tax>=0),
    gross bigint NOT NULL CHECK(gross=net+tax),
    PRIMARY KEY(order_id,revision),
    UNIQUE(order_id,command_id),
    CHECK((reason IS NOT NULL)=(kind IN ('reduce','add','cancel'))),
    CHECK(num_nonnulls(line_id,quantity,unit) IN (0,3)),
    CHECK(kind='add' OR (line_id IS NOT NULL)=(kind IN ('reduce','return')))
);
