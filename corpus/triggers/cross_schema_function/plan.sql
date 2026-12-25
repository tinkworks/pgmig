CREATE SCHEMA app;
CREATE TABLE public.t (
    id integer
);
CREATE FUNCTION app.trg()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$ BEGIN RETURN NEW; END $function$;
CREATE TRIGGER trg AFTER INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION app.trg();
