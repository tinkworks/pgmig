-- Not planned: Postgres renames the parent's NOT NULL with its partitions', and c has it as c_id_not_null.
CREATE TABLE p (id int CONSTRAINT id_required NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (10);
