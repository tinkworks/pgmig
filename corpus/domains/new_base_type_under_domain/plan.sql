DROP DOMAIN public.d;
DROP DOMAIN public.e;
CREATE DOMAIN public.e AS text;
CREATE DOMAIN public.d AS public.e[];
ALTER TABLE public.keep ADD COLUMN a public.d;
