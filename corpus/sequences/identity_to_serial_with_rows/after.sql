CREATE TABLE expected (id int REFERENCES t);
INSERT INTO t (v) VALUES ('new');
INSERT INTO expected VALUES (4);
