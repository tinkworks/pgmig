-- pgmig:data sync public.sizes
CREATE TABLE sizes (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, cm integer NOT NULL, mm integer GENERATED ALWAYS AS (cm * 10) STORED);
INSERT INTO sizes (cm) VALUES (2), (3);
