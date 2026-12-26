INSERT INTO public.u (id, n) VALUES (2, 5);
DO $$ BEGIN
  IF (SELECT count(*) FROM public.u WHERE m = 2) <> 2 THEN RAISE EXCEPTION 'the default is lost'; END IF;
  BEGIN
    INSERT INTO public.u (id, n) VALUES (3, -5);
  EXCEPTION WHEN check_violation THEN RETURN;
  END;
  RAISE EXCEPTION 'the check is lost';
END $$;
