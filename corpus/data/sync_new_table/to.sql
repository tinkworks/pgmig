-- pgmig:data sync public.levels
CREATE TABLE levels (id integer PRIMARY KEY, name text NOT NULL, above integer REFERENCES levels (id));
INSERT INTO levels VALUES (10, 'top', NULL), (9, 'middle', 10), (2, 'bottom', 9);
