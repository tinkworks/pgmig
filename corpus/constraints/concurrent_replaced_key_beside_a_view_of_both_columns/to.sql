-- The view would be gone while the index of y builds, as id changes after the old key goes: plain.
CREATE TABLE t (id bigint, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE VIEW v AS SELECT id, y FROM t;
