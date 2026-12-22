-- Each insert must take the value the old sequence would have given next.
CREATE TABLE expected (id int REFERENCES t);
INSERT INTO t (v) VALUES ('new');
INSERT INTO expected VALUES (4);
CREATE TABLE expected_always (id bigint REFERENCES always);
INSERT INTO always (v) VALUES ('new');
INSERT INTO expected_always VALUES (3);
CREATE TABLE expected_later (id int REFERENCES later);
INSERT INTO later (v) VALUES ('new');
INSERT INTO expected_later VALUES (1000);
CREATE TABLE expected_reset (id int REFERENCES reset);
INSERT INTO reset (v) VALUES ('new');
INSERT INTO expected_reset VALUES (50);
CREATE TABLE expected_backwards (id int REFERENCES backwards);
INSERT INTO backwards (v) VALUES ('new');
INSERT INTO expected_backwards VALUES (-3);
CREATE TABLE expected_quoted (id int REFERENCES "Quoted");
INSERT INTO "Quoted" (v) VALUES ('new');
INSERT INTO expected_quoted VALUES (3);
