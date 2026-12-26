DO $$ BEGIN
    IF (SELECT b FROM public.p_1) <> 6 THEN
        RAISE EXCEPTION 'a value was lost';
    END IF;
END $$;
UPDATE public.p SET b = 1;
