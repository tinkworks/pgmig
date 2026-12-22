CREATE TABLE t (id serial PRIMARY KEY, v text);
INSERT INTO t (v) VALUES ('a'), ('b'), ('c');
CREATE TABLE always (id bigserial PRIMARY KEY, v text);
INSERT INTO always (v) VALUES ('a'), ('b');
-- The new start is past the old position: it holds.
CREATE TABLE later (id serial PRIMARY KEY, v text);
INSERT INTO later (v) VALUES ('a');
-- The next value is 50 itself.
CREATE TABLE reset (id serial PRIMARY KEY, v text);
SELECT setval('reset_id_seq', 50, false);
CREATE SEQUENCE down INCREMENT BY -1;
CREATE TABLE backwards (id int DEFAULT nextval('down') PRIMARY KEY, v text);
INSERT INTO backwards (v) VALUES ('a'), ('b');
CREATE TABLE "Quoted" ("Id" serial PRIMARY KEY, v text);
INSERT INTO "Quoted" (v) VALUES ('a'), ('b');
