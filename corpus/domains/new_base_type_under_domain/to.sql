CREATE DOMAIN public.e AS text;
CREATE DOMAIN public.d AS public.e[];
CREATE TABLE public.keep (id int, a public.d);
