ALTER TABLE public.sources ADD COLUMN added integer;
ALTER TABLE public.sources ALTER COLUMN wider TYPE bigint;
ALTER TABLE public.sources ALTER COLUMN b SET EXPRESSION AS ((("Kept one" + added) + ((wider % (5)::bigint))::integer));
ALTER TABLE public.t ALTER COLUMN b SET EXPRESSION AS ((a * 3));
ALTER TABLE public.to_not_null ALTER COLUMN b SET EXPRESSION AS (COALESCE(a, 0));
ALTER TABLE public.to_not_null ALTER COLUMN b SET NOT NULL;
ALTER TABLE public.to_null ALTER COLUMN b DROP NOT NULL;
ALTER TABLE public.to_null ALTER COLUMN b SET EXPRESSION AS (a);
ALTER TABLE public.sources DROP COLUMN gone;
