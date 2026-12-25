INSERT INTO customers (id, email, first_name) VALUES (1, 'ada@example.com', 'Ada');

-- pgmig:test an email belongs to one customer
-- pgmig:expect error 23505 customers_email_key
INSERT INTO customers (id, email, first_name) VALUES (2, 'ada@example.com', 'Grace');
-- pgmig:expect row 1 | Ada | NULL
SELECT id, first_name, last_name FROM customers;

-- pgmig:test a customer needs an email and a first name
-- pgmig:case no email: email=NULL first_name='Grace' column=email
-- pgmig:case no first name: email='grace@example.com' first_name=NULL column=first_name
-- pgmig:expect error 23502 "${column}"
INSERT INTO customers (id, email, first_name) VALUES (2, ${email}, ${first_name});
