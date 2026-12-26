-- The type of b.a_id changes after its foreign key goes, with the key of a, and the new index of b
-- needs the new type. So b keeps the plain statements too: nothing is built while a has no key.
CREATE TABLE a (id bigint, k text NOT NULL, PRIMARY KEY (k), CONSTRAINT a_id_key UNIQUE (id));
CREATE TABLE b (id int, a_id bigint NOT NULL CONSTRAINT b_a_id_fkey REFERENCES a (id), PRIMARY KEY (id, a_id));
