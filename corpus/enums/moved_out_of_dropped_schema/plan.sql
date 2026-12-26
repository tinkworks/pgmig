CREATE TYPE public.e1 AS ENUM ('teal', 'gold');
ALTER TABLE public.t20 ALTER COLUMN c14 TYPE public.e1 USING c14::text::public.e1;
DROP TYPE app.e1;
DROP SCHEMA app;
