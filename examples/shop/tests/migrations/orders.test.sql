-- pgmig:test orders survive, but for those of nothing
-- pgmig:migrate 20260101000000
INSERT INTO customers (id, email, name) VALUES (1, 'ada@example.com', 'Ada Lovelace');
INSERT INTO orders (id, customer_id, status, cents) VALUES (1, 1, 'paid', 500), (2, 1, 'paid', 0), (3, 1, 'open', 900);

-- pgmig:migrate latest
-- pgmig:expect row 1 | paid | 500
-- pgmig:expect row 3 | open | 900
SELECT id, status, cents FROM orders ORDER BY id;
-- pgmig:expect row 1 | 500
SELECT orders, cents FROM customer_totals;
-- pgmig:expect error 23514
INSERT INTO orders (id, customer_id, cents) VALUES (4, 1, 0);
