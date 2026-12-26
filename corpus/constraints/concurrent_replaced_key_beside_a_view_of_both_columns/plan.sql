ALTER TABLE public.t DROP CONSTRAINT t_key;
DROP VIEW public.v;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
ALTER TABLE public.t ALTER COLUMN y TYPE bigint;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE (y);
CREATE VIEW public.v AS SELECT t.id,
    t.y
   FROM public.t,
    public.one;
