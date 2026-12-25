-- pgmig:migrate 20260101000000

-- pgmig:test names are split
-- pgmig:case first and last: name='Ada Lovelace' first=Ada last=Lovelace
-- pgmig:case one name: name='Ada' first=Ada last=NULL
-- pgmig:case three names: name='Ada King Lovelace' first=Ada last='King Lovelace'
INSERT INTO customers (id, email, name) VALUES (1, 'ada@example.com', ${name});

-- pgmig:migrate 20260201000000
-- pgmig:expect row 1 | ada@example.com | ${first} | ${last}
SELECT id, email, first_name, last_name FROM customers;
