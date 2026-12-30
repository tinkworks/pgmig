CREATE SCHEMA app;
CREATE TYPE app.unit AS ENUM ('kg', 'lb');
CREATE TYPE app.weight AS (amount numeric(10,2), unit app.unit, note text);
CREATE TABLE public.parcels (id integer, weight app.weight, history app.weight[]);
INSERT INTO public.parcels VALUES (1, ROW(1.5, 'kg', 'a "b", c'), ARRAY[ROW(2, 'lb', NULL)::app.weight]);
