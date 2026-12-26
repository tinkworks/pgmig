CREATE TYPE public.unit AS ENUM ('kg', 'lb');
CREATE TYPE public.weight AS (amount numeric(10,2), unit public.unit, note text);
CREATE TABLE public.parcels (id integer, weight public.weight, history public.weight[]);
