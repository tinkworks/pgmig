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
-- It cycled: below its start, which stays, and the row at the start is still there.
CREATE SEQUENCE wrapped_id_seq AS integer START WITH 5 MINVALUE 1 MAXVALUE 10 CYCLE;
CREATE TABLE wrapped (id int DEFAULT nextval('wrapped_id_seq') PRIMARY KEY, v text);
ALTER SEQUENCE wrapped_id_seq OWNED BY wrapped.id;
SELECT setval('wrapped_id_seq', 2);
INSERT INTO wrapped VALUES (5, 'a');
