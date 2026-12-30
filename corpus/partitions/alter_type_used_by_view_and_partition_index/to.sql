-- The parent's change reaches the partition whose own index is built again.
CREATE TABLE p (id int, c text) PARTITION BY LIST (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES IN (1) PARTITION BY LIST (id);
CREATE TABLE p11 PARTITION OF p1 FOR VALUES IN (1);
CREATE INDEX i ON p11 (c) WHERE c > '1';
CREATE VIEW v AS SELECT c FROM p1;
