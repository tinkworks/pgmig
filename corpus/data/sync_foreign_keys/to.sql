-- The table that references the other is declared first: the order of the plan follows the foreign key.
-- pgmig:data sync public.cities
-- pgmig:data sync public.regions
CREATE TABLE regions (code text PRIMARY KEY);
CREATE TABLE cities (id integer PRIMARY KEY, region text NOT NULL REFERENCES regions (code) ON DELETE CASCADE);
INSERT INTO regions VALUES ('new'), ('same');
INSERT INTO cities VALUES (1, 'new'), (3, 'same'), (4, 'new');
