CREATE TABLE regions (code text PRIMARY KEY);
CREATE TABLE cities (id integer PRIMARY KEY, region text NOT NULL REFERENCES regions (code) ON DELETE CASCADE);
INSERT INTO regions VALUES ('old'), ('gone'), ('same');
INSERT INTO cities VALUES (1, 'old'), (2, 'gone'), (3, 'same');
