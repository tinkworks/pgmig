CREATE SCHEMA app;
CREATE TYPE app.e1 AS ENUM ('teal', 'gold');
CREATE TABLE public.t20 (c14 app.e1);
INSERT INTO public.t20 VALUES ('gold');
