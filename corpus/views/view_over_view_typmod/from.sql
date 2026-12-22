CREATE TABLE t (id int, price numeric(10,2));
CREATE VIEW plain AS SELECT id, price FROM t;
CREATE VIEW over_view AS SELECT price FROM plain;
