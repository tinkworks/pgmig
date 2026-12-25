-- Every test starts with these.
INSERT INTO customers (id, email, first_name) VALUES (1, 'ada@example.com', 'Ada'), (2, 'grace@example.com', 'Grace');
INSERT INTO orders (id, customer_id, status, cents) VALUES (1, 1, 'paid', 500), (2, 1, 'paid', 250), (3, 1, 'open', 900);

-- pgmig:test an order is refused
-- pgmig:case of nothing: customer=1 status='open' cents=0 code=23514
-- pgmig:case below zero: customer=1 status='open' cents=-1 code=23514
-- pgmig:case of nobody: customer=9 status='open' cents=100 code=23503
-- pgmig:case with an unknown status: customer=1 status='lost' cents=100 code=22P02
-- pgmig:expect error ${code}
INSERT INTO orders (id, customer_id, status, cents) VALUES (4, ${customer}, ${status}, ${cents});
-- pgmig:expect true
SELECT count(*) = 3 FROM orders;

-- pgmig:test an order starts open
INSERT INTO orders (id, customer_id, cents) VALUES (4, 2, 100);
-- pgmig:expect row open
SELECT status FROM orders WHERE id = 4;

-- pgmig:test totals count paid orders only
-- pgmig:expect row 1 | 2 | 750
-- pgmig:expect row 2 | 0 | 0
SELECT customer_id, orders, cents FROM customer_totals ORDER BY customer_id;

-- pgmig:test a customer's orders go with them
DELETE FROM customers WHERE id = 1;
-- pgmig:expect no rows
SELECT id FROM orders;
