-- A foreign key over the very column of the key it uses: the key is added first, whatever the names.
CREATE TABLE t7 (
    c3 int GENERATED ALWAYS AS IDENTITY,
    CONSTRAINT pk13 PRIMARY KEY (c3)
);
ALTER TABLE t7 ADD CONSTRAINT fk8 FOREIGN KEY (c3) REFERENCES t7 (c3) ON DELETE SET NULL;
-- The keys of two tables that reference each other.
CREATE TABLE a (id int NOT NULL, CONSTRAINT a_pkey PRIMARY KEY (id));
CREATE TABLE b (id int NOT NULL, CONSTRAINT b_pkey PRIMARY KEY (id));
ALTER TABLE a ADD CONSTRAINT a_fk FOREIGN KEY (id) REFERENCES b (id);
ALTER TABLE b ADD CONSTRAINT b_fk FOREIGN KEY (id) REFERENCES a (id);
