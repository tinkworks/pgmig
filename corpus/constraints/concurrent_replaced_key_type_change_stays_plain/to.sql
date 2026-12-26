-- The old key goes before the type of its column changes, and the new index needs the new type.
CREATE TABLE t (id bigint, k text NOT NULL, PRIMARY KEY (id, k));
