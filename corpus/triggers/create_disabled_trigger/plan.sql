CREATE TABLE public.t (
    id integer,
    name text
);
CREATE FUNCTION public.trg()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$ BEGIN RETURN NEW; END $function$;
CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();
ALTER TABLE public.t DISABLE TRIGGER trg;
