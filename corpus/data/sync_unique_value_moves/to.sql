-- pgmig:data sync public.plans
CREATE TABLE plans (code text PRIMARY KEY, label text NOT NULL UNIQUE);
INSERT INTO plans VALUES ('a', 'Old'), ('b', 'Pro'), ('d', 'Basic');
