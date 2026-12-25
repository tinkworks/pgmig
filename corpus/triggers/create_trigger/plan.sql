CREATE TABLE public.t (
    id integer,
    name text
);
CREATE FUNCTION public.trg()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$ BEGIN RETURN NEW; END $function$;
CREATE TRIGGER trg BEFORE INSERT OR UPDATE OF id, name ON public.t FOR EACH ROW WHEN (new.id > 0) EXECUTE FUNCTION public.trg();
COMMENT ON TRIGGER trg ON public.t IS 'audits rows';
