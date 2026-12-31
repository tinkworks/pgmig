-- The default calls a new function, which comes before the build with it: id is never without a value.
CREATE FUNCTION next_id() RETURNS int LANGUAGE sql AS 'SELECT (random() * 1000000000)::int';
CREATE TABLE t (id int DEFAULT public.next_id(), k int NOT NULL, PRIMARY KEY (id, k));
