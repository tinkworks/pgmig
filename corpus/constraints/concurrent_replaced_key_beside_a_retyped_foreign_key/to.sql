-- The foreign key goes for the type changes, and is back before the build.
CREATE TABLE r (k bigint CONSTRAINT r_key UNIQUE);
CREATE TABLE t (id int, k bigint CONSTRAINT t_fk REFERENCES r (k), CONSTRAINT t_key UNIQUE (id, k));
