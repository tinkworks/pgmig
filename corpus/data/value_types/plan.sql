UPDATE public.vals SET t = E'it''s a \\ and
a line -- pgmig:commit', b = NULL, n = '-2.25', f = '1e+100', d = '1999-12-31', tz = '2026-06-01 00:00:00+00', ts = '2026-01-02 03:04:05.678', j = '{"k": "it''s"}', bin = E'\\xdeadbeef', a = E'{"a,b",NULL,"\\""}', u = 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', "Mixed Case" = '' WHERE id = '2';
