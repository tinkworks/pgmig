-- The new key is built under a temporary name while the old one is there, then replaces it.
CREATE TABLE t (id int, k text NOT NULL, PRIMARY KEY (id, k));
-- SET NOT NULL is committed before the build; the new column is added before it too.
CREATE TABLE n (id int, k text, added int NOT NULL DEFAULT 0, PRIMARY KEY (id, k, added));
