-- The foreign key stays: it is away while both tables become logged, and comes back after that.
CREATE TABLE p (id int, k int NOT NULL, PRIMARY KEY (id, k), CONSTRAINT p_id_key UNIQUE (id));
CREATE TABLE c (p_id int CONSTRAINT c_fk REFERENCES p (id));
