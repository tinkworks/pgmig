-- SET UNLOGGED on p, and SET LOGGED on d, wait for the foreign key that refuses them. It goes after the
-- new indexes are built.
CREATE UNLOGGED TABLE p (id int, k int NOT NULL, PRIMARY KEY (id, k));
CREATE TABLE c (p_id int);
CREATE UNLOGGED TABLE q (id int, k int NOT NULL, PRIMARY KEY (id, k));
CREATE TABLE d (q_id int);
