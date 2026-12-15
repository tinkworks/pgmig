CREATE TABLE public.t (a int, b int, c int GENERATED ALWAYS AS (a + b) STORED);
CREATE TABLE public.fresh (a int, b int GENERATED ALWAYS AS ((a * 2)) STORED);
