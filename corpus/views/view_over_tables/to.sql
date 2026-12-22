CREATE TYPE mood AS ENUM ('sad', 'ok');
CREATE TABLE t (id int PRIMARY KEY, s text, price numeric(10,2), code varchar(8), at timestamptz, m mood, tags text[]);
CREATE SCHEMA app;
CREATE TABLE app.t (id bigint, flag bool);
CREATE VIEW plain AS SELECT id, s, price, code, at, m, tags FROM t;
CREATE VIEW computed AS SELECT count(*) AS n, sum(price) AS total, max(at) AS latest, id + 1 AS next FROM t GROUP BY id;
CREATE VIEW over_view AS SELECT id, m FROM plain;
CREATE VIEW app.other AS SELECT id, flag FROM app.t;
COMMENT ON VIEW over_view IS 'the other views stay as they are';
