-- The key of b is replaced with the plain statements in one transaction, then the index of aa is built.
CREATE TABLE aa (id int UNIQUE);
CREATE TABLE b (id bigint, k text NOT NULL, PRIMARY KEY (id, k));
