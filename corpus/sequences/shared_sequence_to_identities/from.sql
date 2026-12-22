-- Dropped with the plan: both identities go on from it.
CREATE TABLE a (id serial PRIMARY KEY, v text);
CREATE TABLE b (id int DEFAULT nextval('a_id_seq') PRIMARY KEY, v text);
INSERT INTO a (v) VALUES ('a'), ('b');
INSERT INTO b (v) VALUES ('a');
-- Kept: d still uses it.
CREATE SEQUENCE kept;
CREATE TABLE c (id bigint DEFAULT nextval('kept') PRIMARY KEY, v text);
CREATE TABLE d (id bigint DEFAULT nextval('kept') PRIMARY KEY, v text);
INSERT INTO c (v) VALUES ('a'), ('b');
