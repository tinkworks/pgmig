-- Orders of nothing were once let in.
DELETE FROM orders WHERE cents <= 0;

ALTER TABLE orders ADD CONSTRAINT orders_cents_check CHECK (cents > 0);

CREATE VIEW customer_totals AS
SELECT c.id AS customer_id, count(o.id) AS orders, COALESCE(sum(o.cents), 0) AS cents
FROM customers c
LEFT JOIN orders o ON o.customer_id = c.id AND o.status = 'paid'
GROUP BY c.id;
