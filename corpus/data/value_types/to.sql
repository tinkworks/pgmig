-- pgmig:data sync public.vals
CREATE TABLE vals (
    id integer PRIMARY KEY, t text, b boolean, n numeric(10,2), f double precision, d date, tz timestamp with time zone,
    ts timestamp without time zone, j jsonb, bin bytea, a text[], u uuid, "Mixed Case" text
);
-- Row 1 is written another way and is the same.
INSERT INTO vals VALUES
    (1, 'same', 'yes', 1.50, 1e-1, 'January 2, 2026', '2026-01-02 05:04:05+02', '2026-01-02T03:04:05', '{"a":[1,2],"b":1}', '\x00FF', ARRAY['x', 'y z'], 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 'm'),
    (2, 'it''s a \ and
a line -- pgmig:commit', NULL, -2.25, 1e100, '1999-12-31', '2026-06-01 00:00:00+00', '2026-01-02 03:04:05.678', '{"k": "it''s"}', '\xdeadbeef', ARRAY['a,b', NULL, '"'], 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '');
