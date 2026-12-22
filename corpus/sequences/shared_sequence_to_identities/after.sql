CREATE TABLE expected_a (id int REFERENCES a);
INSERT INTO a (v) VALUES ('new');
INSERT INTO expected_a VALUES (4);
CREATE TABLE expected_b (id int REFERENCES b);
INSERT INTO b (v) VALUES ('new');
INSERT INTO expected_b VALUES (4);
CREATE TABLE expected_c (id bigint REFERENCES c);
INSERT INTO c (v) VALUES ('new');
INSERT INTO expected_c VALUES (3);
