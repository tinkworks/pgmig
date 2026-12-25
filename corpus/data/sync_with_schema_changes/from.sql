CREATE TABLE statuses (code text PRIMARY KEY, legacy integer NOT NULL, sort integer, CONSTRAINT short CHECK (length(code) < 6));
INSERT INTO statuses VALUES ('open', 1, NULL), ('shut', 2, 2);
CREATE TABLE orders (id integer PRIMARY KEY, status text NOT NULL);
INSERT INTO orders VALUES (1, 'open'), (2, 'cancelled');
