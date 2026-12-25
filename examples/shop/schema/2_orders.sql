CREATE TYPE order_status AS ENUM ('open', 'paid', 'cancelled');

CREATE TABLE orders (
    id integer PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers (id) ON DELETE CASCADE,
    status order_status NOT NULL DEFAULT 'open',
    cents integer NOT NULL,
    CONSTRAINT orders_cents_check CHECK (cents > 0)
);

CREATE VIEW customer_totals AS
SELECT c.id AS customer_id, count(o.id) AS orders, COALESCE(sum(o.cents), 0) AS cents
FROM customers c
LEFT JOIN orders o ON o.customer_id = c.id AND o.status = 'paid'
GROUP BY c.id;
