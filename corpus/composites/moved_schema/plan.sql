CREATE TYPE public.unit AS ENUM ('kg', 'lb');
CREATE TYPE public.weight AS (
    amount numeric(10,2),
    unit public.unit,
    note text
);
ALTER TABLE public.parcels ALTER COLUMN weight TYPE public.weight USING weight::text::public.weight;
ALTER TABLE public.parcels ALTER COLUMN history TYPE public.weight[] USING history::text::public.weight[];
DROP TYPE app.weight;
DROP TYPE app.unit;
DROP SCHEMA app;
