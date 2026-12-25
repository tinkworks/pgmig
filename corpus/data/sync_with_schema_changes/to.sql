-- pgmig:data sync public.statuses
CREATE TABLE statuses (code text PRIMARY KEY, sort integer NOT NULL, label text, CONSTRAINT has_label CHECK (label <> ''));
CREATE UNIQUE INDEX statuses_label ON statuses (label);
CREATE TABLE orders (id integer PRIMARY KEY, status text NOT NULL REFERENCES statuses (code));
INSERT INTO statuses VALUES ('open', 1, 'Open'), ('cancelled', 3, 'Cancelled');
