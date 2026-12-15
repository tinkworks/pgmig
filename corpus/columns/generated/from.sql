CREATE TABLE public.t (a int, b int);
CREATE TABLE public.gone (a int, b int GENERATED ALWAYS AS (a * 2) STORED);
