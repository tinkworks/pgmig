CREATE TABLE vals (
    id integer PRIMARY KEY, t text, b boolean, n numeric(10,2), f double precision, d date, tz timestamp with time zone,
    ts timestamp without time zone, j jsonb, bin bytea, a text[], u uuid, "Mixed Case" text
);
INSERT INTO vals VALUES
    (1, 'same', true, 1.5, 0.1, '2026-01-02', '2026-01-02 03:04:05+00', '2026-01-02 03:04:05', '{"b": 1, "a": [1, 2]}', '\x00ff', '{x,"y z"}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'm'),
    (2, 'change', true, 1, 1, '2026-01-02', '2026-01-02 03:04:05+00', '2026-01-02 03:04:05', '{}', '\x', '{}', NULL, NULL);
