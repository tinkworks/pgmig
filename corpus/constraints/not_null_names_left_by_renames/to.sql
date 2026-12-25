CREATE TABLE accounts (id int CONSTRAINT users_pkey PRIMARY KEY, full_name text NOT NULL);
-- The server would not give these the names that the renamed table and column still have.
CREATE TABLE users (id int NOT NULL, name text NOT NULL);
CREATE TABLE t (b int NOT NULL, a int NOT NULL);
