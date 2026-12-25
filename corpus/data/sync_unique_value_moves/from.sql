CREATE TABLE plans (code text PRIMARY KEY, label text NOT NULL UNIQUE);
INSERT INTO plans VALUES ('a', 'Basic'), ('b', 'Pro'), ('c', 'Old');
