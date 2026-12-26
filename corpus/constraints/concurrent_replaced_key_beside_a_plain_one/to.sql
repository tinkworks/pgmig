-- The key of a keeps the plain statements, as the type of its column changes. It and the foreign key
-- to a do not go before the index of b is built, which commits what comes before it.
CREATE TABLE a (id bigint, k text NOT NULL, u int, PRIMARY KEY (id, k), CONSTRAINT a_u_key UNIQUE (u) DEFERRABLE, CONSTRAINT a_u_k_key UNIQUE (u, k), CONSTRAINT a_u_only UNIQUE (u));
CREATE TABLE b (id int, k text NOT NULL, PRIMARY KEY (id, k));
CREATE TABLE c (u int CONSTRAINT c_u_fkey REFERENCES a (u));
