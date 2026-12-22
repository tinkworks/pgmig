CREATE TABLE expected (id int REFERENCES t);
INSERT INTO t (v) VALUES ('new');
INSERT INTO expected VALUES (4);
CREATE TABLE expected_wrapped (id int REFERENCES wrapped);
INSERT INTO wrapped (v) VALUES ('new');
INSERT INTO expected_wrapped VALUES (3);
