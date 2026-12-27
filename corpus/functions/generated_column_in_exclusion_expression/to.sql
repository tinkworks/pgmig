CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 2';
CREATE TABLE t (
    n int,
    g int GENERATED ALWAYS AS (f(n)) STORED,
    CONSTRAINT t_range EXCLUDE USING gist (int4range(g, g + 1) WITH &&),
    CONSTRAINT t_where EXCLUDE USING btree (n WITH =) WHERE (g > 0)
);
