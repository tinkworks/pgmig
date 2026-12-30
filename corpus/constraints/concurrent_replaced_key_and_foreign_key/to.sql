-- The foreign key goes and comes back in the transaction that replaces the key it uses, and the
-- index of the other table is built after that.
CREATE TABLE p (id int, code text NOT NULL, a int, PRIMARY KEY (id, code), CONSTRAINT p_id_key UNIQUE (id));
CREATE INDEX p_new_idx ON p (a, id);
CREATE TABLE c (p_id int CONSTRAINT c_p_id_fkey REFERENCES p (id));
CREATE INDEX a_idx ON c (p_id);
