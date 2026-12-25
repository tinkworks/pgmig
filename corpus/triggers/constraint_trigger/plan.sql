CREATE TABLE public.ref (
    id integer NOT NULL,
    CONSTRAINT ref_pkey PRIMARY KEY (id)
);
CREATE TABLE public.t (
    id integer
);
CREATE FUNCTION public.trg()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$ BEGIN RETURN NEW; END $function$;
CREATE CONSTRAINT TRIGGER trg_const AFTER INSERT ON public.t FROM public.ref DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION public.trg();
